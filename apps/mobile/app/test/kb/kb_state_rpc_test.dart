import 'dart:async';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';
import 'kb_fake_host.dart';

void main() {
  group('Mobile KB Riverpod State & Live kb.* RPC Parity', () {
    Future<
      ({
        ProviderContainer container,
        FakeKbHostServer server,
        FakeRpcTransport transport,
        FakeRpcTransport Function() latestTransport,
        FakeHostConnectionDriver driver,
        HostId hostId,
      })
    >
    createConnectedHarness({
      DateTime? fixedClock,
      int assetMaxBytes = 200 * 1024 * 1024,
      Duration debounce = const Duration(milliseconds: 40),
      KbLocalStore? testStorage,
    }) async {
      final store = InMemorySecureStore();
      final localStore = testStorage ?? InMemoryKbLocalStore();
      final hostKey = await testHostKeyPair(seedByte: 91);
      final hostId = await hostKey.fingerprintHex();
      final server = FakeKbHostServer(hostId: hostId);

      late FakeRpcTransport currentTransport;
      late FakeHostConnectionDriver currentDriver;

      final factory = FakeHostConnectionDriverFactory(
        driverBuilder: (_) {
          currentTransport = FakeRpcTransport();
          server.attach(currentTransport);
          currentDriver = FakeHostConnectionDriver(
            transport: currentTransport,
            connectChannel: TransportChannel.lan,
          );
          return currentDriver;
        },
      );

      var uuidSequence = 0;
      final container = ProviderContainer(
        overrides: <Override>[
          secureStoreProvider.overrideWithValue(store),
          connectionDriverFactoryProvider.overrideWithValue(factory),
          kbLocalStoreProvider.overrideWithValue(localStore),
          kbAssetCacheMaxBytesProvider.overrideWithValue(assetMaxBytes),
          kbAutosaveDebounceProvider.overrideWithValue(debounce),
          clockProvider.overrideWithValue(
            () => fixedClock ?? DateTime(2026, 12, 7, 14, 5),
          ),
          uuidGeneratorProvider.overrideWithValue(
            () =>
                '00000000-0000-4000-8000-${(++uuidSequence).toString().padLeft(12, '0')}',
          ),
        ],
      );

      await container
          .read(hostProfilesProvider.notifier)
          .savePairedHost(
            hostId: hostId,
            hostName: '测试开发主机',
            hostPublicKey: hostKey.publicKeyBase64Url,
            relayUrl: 'wss://relay.example.com/ws/v1/connect',
            relayToken: 'tok-kb-1',
          );

      // Instantiate kbProvider before connecting so listener attaches cleanly.
      container.read(kbProvider);
      await container.read(connectionProvider.notifier).connectToHost(hostId);
      // Let microtasks + initial kb.list/kb.subscribe/kb.tree finish.
      await Future<void>.delayed(const Duration(milliseconds: 40));

      return (
        container: container,
        server: server,
        transport: currentTransport,
        latestTransport: () => currentTransport,
        driver: currentDriver,
        hostId: hostId,
      );
    }

    test('待办写入校验版本和摘要，冲突时不改变本地草稿', () async {
      final h = await createConnectedHarness(
        debounce: const Duration(seconds: 30),
      );
      addTearDown(h.container.dispose);
      final n = h.container.read(kbProvider.notifier);
      final lib = h.container.read(kbProvider).activeKb!;
      final tab = (await n.openNote('engineering/架构决策.md'))!;
      final record = h.server.notesByKb[lib.id]![tab.relPath]!;
      final before = record.rawContent;
      final initial = await n.queryTasks(lib, checked: false, query: '32 KiB');
      final item = initial.items.single;
      expect(kbTaskBlock(tab, item), item.blockIndex);
      final edit = KbTaskSetCheckedParams(
        kbId: lib.id,
        relPath: item.relPath,
        blockIndex: item.blockIndex,
        checked: true,
        baseRevision: item.revision,
        expectedSha256: item.contentSha256,
      );
      final undo = await n.applyTask(lib, edit);
      expect(record.rawContent, before.replaceFirst('[ ]', '[x]'));
      expect(
        h.container.read(kbProvider).activeTab!.workingRawContent,
        record.rawContent,
      );
      await n.applyTask(lib, undo);
      expect(record.rawContent, before);
      record.rawContent += '主机新增';
      await expectLater(n.applyTask(lib, edit), throwsStateError);
      expect(record.rawContent, endsWith('主机新增'));
      n.editTabContent(tab.key, '保留这份本地草稿');
      final requests = h.server.invokedMethods.length;
      await expectLater(n.applyTask(lib, edit), throwsStateError);
      expect(
        h.server.invokedMethods.skip(requests),
        isNot(contains(RpcMethods.kbTaskSetChecked)),
      );
      expect(
        h.container.read(kbProvider).activeTab!.workingRawContent,
        '保留这份本地草稿',
      );
    });

    test('主机已落盘但回执丢失时，只核对原提交编号，保留之后编辑的版本', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final n = h.container.read(kbProvider.notifier);
      final lib = h.container.read(kbProvider).activeKb!;
      final book = h.container.read(kbPersonalProvider);
      await book.ready;
      void edit(String text, {bool submit = false}) => book.edit(
        lib,
        title: '丢回执',
        body: text,
        tasks: false,
        anchor: 0,
        focus: 0,
        submit: submit,
      );
      edit('原文', submit: true);
      expect(await book.flush(), isTrue);
      final first = book.draft(lib)!;
      h.server.loseCaptureReply = true;
      await expectLater(
        n.saveCapture(
          lib,
          title: first.title,
          text: first.body,
          tasks: false,
          captureId: first.token,
        ),
        throwsA(isA<RpcRemoteException>()),
      );
      expect(h.server.captureReceipts.length, 1);
      final path = await n.reconcileCapture(lib);
      expect(path, '归档/收件箱/丢回执.md');
      expect(book.draft(lib), isNull);
      expect(
        await n.saveCapture(
          lib,
          title: first.title,
          text: first.body,
          tasks: false,
          captureId: first.token,
          firstAttempt: false,
        ),
        path,
      );
      expect(
        h.server.notesByKb[lib.id]!.keys.where((p) => p.contains('丢回执')),
        hasLength(1),
      );
      edit('另一次记录', submit: true);
      final next = book.draft(lib)!;
      final pending = n.reconcileCapture(lib);
      edit('已经补充了内容');
      expect(await pending, isNull);
      expect(book.draft(lib)!.token, isNot(next.token));
      expect(book.draft(lib)!.body, '已经补充了内容');
      expect(await n.reconcileCapture(lib), isNull);
      expect(h.server.captureReceipts.length, 1);
    });

    test('速记使用原主机的收件箱，避免重名，不打开新标签或串到新库', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final n = h.container.read(kbProvider.notifier);
      final lib = h.container.read(kbProvider).activeKb!;
      final initial = await n.openNote('engineering/架构决策.md');
      expect(lib.manifest, isNull);
      expect(lib.rootPath, isNull);
      expect(lib.inboxDir, '归档/收件箱');
      final path = await n.saveCapture(
        lib,
        title: '',
        text: '核对版本\n- [x] 回看文档',
        tasks: true,
      );
      final second = await n.saveCapture(
        lib,
        title: '核对版本.md',
        text: '新内容',
        tasks: false,
      );
      expect(path, '归档/收件箱/核对版本.md');
      expect(second, '归档/收件箱/核对版本 2.md');
      expect(
        h.server.notesByKb[lib.id]![path]!.rawContent,
        '- [ ] 核对版本\n- [x] 回看文档',
      );
      expect(h.server.notesByKb[lib.id]![second]!.rawContent, '新内容');
      expect(h.container.read(kbProvider).activeTab?.key, initial!.key);
      await n.selectKb('kb_docs');
      await expectLater(
        n.saveCapture(lib, title: '', text: '跨库禁止', tasks: false),
        throwsStateError,
      );
      expect(
        h.server.notesByKb['kb_docs']!.values.any(
          (v) => v.rawContent == '跨库禁止',
        ),
        isFalse,
      );
    });

    test('离线待办仅来自原主机缓存，断线不发送勾选', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final n = h.container.read(kbProvider.notifier);
      final lib = h.container.read(kbProvider).activeKb!;
      await n.openNote('engineering/架构决策.md');
      await h.container.read(connectionProvider.notifier).disconnect();
      await Future<void>.delayed(const Duration(milliseconds: 40));
      final result = await n.queryTasks(lib, checked: false);
      expect(result.items.single.label, contains('32 KiB'));
      expect(result.total, 2);
      final item = result.items.single;
      expect(
        kbTaskBlock(h.container.read(kbProvider).activeTab!, item),
        item.blockIndex,
      );
      await expectLater(
        n.applyTask(
          lib,
          KbTaskSetCheckedParams(
            kbId: lib.id,
            relPath: item.relPath,
            blockIndex: item.blockIndex,
            checked: true,
            baseRevision: item.revision,
            expectedSha256: item.contentSha256,
          ),
        ),
        throwsStateError,
      );
      expect(
        h.server.invokedMethods,
        isNot(contains(RpcMethods.kbTaskSetChecked)),
      );
    });

    test('不完整或摘要不符的图片不能进入离线缓存', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      const path = 'assets/错误图片.png';
      var calls = 0;
      h.transport.onRequest = (req, t) {
        if (req.method != RpcMethods.kbAssetReadChunk) {
          h.server.handleRequest(req, t);
          return;
        }
        calls++;
        t.respondSuccess(
          req.id,
          KbAssetReadChunkResult(
            asset: const KbAssetSummary(
              byteSize: 1,
              mimeType: 'image/png',
              relPath: path,
              sha256: 'not-the-digest',
            ),
            chunkBytes: 1,
            dataBase64: 'AQ==',
            hasMore: false,
            offset: calls == 1 ? 3 : 0,
          ).toJson(),
        );
      };
      for (var i = 0; i < 2; i++) {
        await expectLater(
          notifier.fetchAssetBytes(kbId: 'kb_arch', relPath: path),
          throwsStateError,
        );
        expect(
          notifier.assetCache.cachedShaForPath(
            'kb_arch',
            path,
            hostId: h.hostId,
          ),
          isNull,
        );
      }
    });

    test(
      'a late save reply cannot delete a newer draft while switching offline',
      () async {
        final disk = _SlowNoteCache();
        final h = await createConnectedHarness(
          testStorage: disk,
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final n = h.container.read(kbProvider.notifier);
        final tab = (await n.openNote('engineering/架构决策.md'))!;
        n.editTabContent(tab.key, '在主机提交的版本');
        disk.hold = true;
        final write = n.saveTabNow(tab.key);
        await disk.started.future.timeout(const Duration(seconds: 3));
        n.editTabContent(tab.key, '断线前补充的一句');
        await h.container.read(connectionProvider.notifier).disconnect();
        await Future<void>.delayed(const Duration(milliseconds: 30));
        expect(
          n.offlineCache.getDraft(tab.kbId, tab.relPath)?.rawContent,
          '断线前补充的一句',
        );
        disk.release.complete();
        await write;
        expect(
          n.offlineCache.getDraft(tab.kbId, tab.relPath)?.rawContent,
          '断线前补充的一句',
        );
      },
    );

    test(
      'a delayed note read cannot replace input typed after the request',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final n = h.container.read(kbProvider.notifier);
        final tab = (await n.openNote('engineering/架构决策.md'))!;
        final started = Completer<void>(), release = Completer<void>();
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbNoteRead && !started.isCompleted) {
            started.complete();
            await release.future;
          }
          h.server.handleRequest(req, t);
        };
        final opening = n.openNote(tab.relPath);
        await started.future.timeout(const Duration(seconds: 3));
        n.editTabContent(tab.key, '请求发出后输入');
        release.complete();
        await opening;
        expect(
          h.container.read(kbProvider).activeTab!.workingRawContent,
          '请求发出后输入',
        );
        expect(h.container.read(kbProvider).activeTab!.isDirty, isTrue);
      },
    );

    test(
      'a late batch rollback does not reload the newly active unsaved tab',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final n = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final other = (await n.openNote('engineering/存储设计.md'))!;
        await n.openNote(path);
        final started = Completer<void>(), release = Completer<void>();
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbHistoryRestore) {
            started.complete();
            await release.future;
            t.respondSuccess(
              req.id,
              const KbHistoryRestoreResult(
                restoredCount: 1,
                restoredPaths: [path],
              ).toJson(),
            );
            return;
          }
          h.server.handleRequest(req, t);
        };
        final restoring = n.restoreHistoryBatch('test_batch');
        await started.future.timeout(const Duration(seconds: 3));
        n.activateTab(other.key);
        n.editTabContent(other.key, '另一篇正在修改的原文');
        release.complete();
        expect(await restoring, isTrue);
        expect(
          h.container.read(kbProvider).activeTab?.workingRawContent,
          '另一篇正在修改的原文',
        );
        expect(h.container.read(kbProvider).activeTab?.isDirty, isTrue);
      },
    );

    test(
      'executes full shared kb.* lifecycle with ZERO desktop_only calls and strictly redacted rootPath',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);

        final notifier = h.container.read(kbProvider.notifier);
        final state = h.container.read(kbProvider);

        // Mobile strictly strips rootPath even when server fixture provides one.
        expect(state.kbs, hasLength(2));
        for (final kb in state.kbs) {
          expect(kb.rootPath, isNull);
        }
        expect(state.activeKbId, equals('kb_arch'));
        expect(h.server.subscribedKbIds, contains('kb_arch'));
        expect(state.totalNotes, equals(2));

        // Open note, inspect backlinks/outlinks/history, bookmark, search, daily note, rename, delete, restore.
        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab, isNotNull);
        expect(tab!.baseRevision, equals(1));
        await notifier.loadInspectorForActiveTab();
        final inspected = h.container.read(kbProvider);
        expect(inspected.outlinks, hasLength(1));
        expect(inspected.historySnapshots, hasLength(1));

        final diff = await notifier.loadHistoryDiff('snap_init_1');
        expect(diff?.unifiedDiff, contains('架构决策'));

        await notifier.searchNotes(text: '存储', tag: 'storage');
        expect(h.container.read(kbProvider).searchHits, isNotEmpty);

        final daily = await notifier.openDailyNote(date: '2026-12-07');
        expect(daily?.relPath, equals('daily/2026-12-07.md'));

        // Rename note -> triggers backlink auto-refactor!
        final renamed = await notifier.renameNote(
          fromRelPath: 'engineering/存储设计.md',
          toRelPath: 'engineering/存储架构.md',
        );
        expect(renamed?.updatedBacklinks, equals(1));
        expect(
          h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.rawContent,
          contains('engineering/存储架构'),
        );

        // Soft delete -> appears in trash -> restore -> purge.
        expect(await notifier.deleteNote('daily/2026-12-07.md'), isTrue);
        final trash = h.container.read(kbProvider).trashItems;
        expect(trash, hasLength(1));
        expect(await notifier.restoreTrashItem(trash.single.id), isTrue);

        // Switch KB -> unsubscribes previous & subscribes next.
        await notifier.selectKb('kb_docs');
        expect(h.server.subscribedKbIds, contains('kb_docs'));
        expect(h.server.subscribedKbIds, isNot(contains('kb_arch')));

        // STRICT MOBILE SECURITY INVARIANT: 0 desktop_only calls!
        for (final method in h.server.invokedMethods) {
          expect(
            DesktopOnlyRpcMethods.all,
            isNot(contains(method)),
            reason: 'Mobile MUST NEVER invoke desktop_only method $method',
          );
          expect(
            RpcMethods.mobileAllowed,
            contains(method),
            reason: 'Method $method must be in RpcMethods.mobileAllowed',
          );
        }
      },
    );

    test(
      'closing before debounce saves the edit and retains a conflicted tab',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final original = h.server.notesByKb['kb_arch']![path]!;
        final tab = (await notifier.openNote(path))!;
        notifier.editTabContent(tab.key, '关闭前刚输入');
        expect(await notifier.closeTab(tab.key), isTrue);
        expect(original.rawContent, '关闭前刚输入');
        expect(h.container.read(kbProvider).openTabs, isEmpty);

        final reopened = (await notifier.openNote(path))!;
        original.rawContent = '其他设备刚保存';
        original.revision++;
        notifier.editTabContent(reopened.key, '保留我的未保存内容');
        expect(await notifier.closeTab(reopened.key), isFalse);
        final pending = h.container.read(kbProvider).activeTab!;
        expect(pending.workingRawContent, '保留我的未保存内容');
        expect(pending.saveStatus, KbSaveStatus.conflict);
        expect(original.rawContent, '其他设备刚保存');
      },
    );

    test(
      'serializes saves per note and preserves input typed during a save',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final tab = (await notifier.openNote(path))!;
        final started = Completer<void>();
        final release = Completer<void>();
        final revisions = <int>[];
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbNoteUpdate) {
            final p = KbNoteUpdateParams.fromJson(
              req.params! as Map<String, Object?>,
            );
            revisions.add(p.baseRevision);
            if (!started.isCompleted) {
              started.complete();
              await release.future;
            }
          }
          h.server.handleRequest(req, t);
        };
        notifier.editTabContent(tab.key, '第一段');
        final first = notifier.saveTabNow(tab.key);
        await started.future;
        notifier.editTabContent(tab.key, '第一段\n\n第二段  ');
        final second = notifier.saveTabNow(tab.key);
        await Future<void>.delayed(Duration.zero);
        final sentBeforeRelease = revisions.length;
        release.complete();
        final results = await Future.wait([first, second]);
        expect(sentBeforeRelease, 1);
        expect(results, [true, true]);
        expect(revisions, [1, 2]);
        expect(
          h.server.notesByKb['kb_arch']![path]!.rawContent,
          '第一段\n\n第二段  ',
        );
        final saved = h.container.read(kbProvider).activeTab!;
        expect(saved.isDirty, isFalse);
        expect(saved.baseRevision, 3);
        expect(saved.activeConflict, isNull);
      },
    );

    test('离线慢盘连打只追加最后一版，关页等待最新万行正文写入', () async {
      final disk = _SlowNoteCache();
      final h = await createConnectedHarness(testStorage: disk);
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      const path = 'engineering/架构决策.md';
      final tab = (await notifier.openNote(path))!;
      await h.container.read(connectionProvider.notifier).disconnect();
      disk.holdDraft = true;
      final body = '今天的进展 🌿\n' * 9999;
      notifier.editTabContent(tab.key, '$body第 1 稿');
      await disk.started.future;
      for (var i = 2; i <= 80; i++) {
        notifier.editTabContent(tab.key, '$body第 $i 稿');
      }
      final close = notifier.closeTab(tab.key);
      await Future<void>.delayed(Duration.zero);
      expect(h.container.read(kbProvider).activeTab, isNotNull);
      expect(disk.draftWrites, 1);
      disk.release.complete();
      expect(await close, isTrue);
      expect(h.container.read(kbProvider).openTabs, isEmpty);
      final cache = KbOfflineCache(store: disk).forHost(h.hostId);
      await cache.hydrate();
      expect(
        cache.getDraft(tab.kbId, path)?.rawContent == '$body第 80 稿',
        isTrue,
      );
      expect(disk.draftWrites, 2);
    });

    test(
      'closing an offline tab persists the latest edit without resurrecting it',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final tab = (await notifier.openNote(path))!;
        await h.container.read(connectionProvider.notifier).disconnect();
        notifier.editTabContent(tab.key, '离线第一行');
        notifier.editTabContent(tab.key, '离线第一行\n第二行');
        expect(await notifier.closeTab(tab.key), isTrue);
        expect(h.container.read(kbProvider).openTabs, isEmpty);
        expect(
          notifier.offlineCache.getDraft(tab.kbId, path)!.rawContent,
          '离线第一行\n第二行',
        );
        expect(
          (await notifier.openNote(path))!.workingRawContent,
          '离线第一行\n第二行',
        );
      },
    );

    test(
      'disconnect before debounce preserves the latest draft and its host',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final tab = (await notifier.openNote('engineering/架构决策.md'))!;
        notifier.editTabContent(tab.key, '刚输入就断网');
        await h.container.read(connectionProvider.notifier).disconnect();
        await Future<void>.delayed(Duration.zero);
        final draft = notifier.offlineCache.getDraft(tab.kbId, tab.relPath);
        expect(draft?.rawContent, '刚输入就断网');
        expect(draft?.hostId, h.hostId);
        expect(draft?.baseSha256, tab.note.contentSha256);
        expect(
          h.container.read(kbProvider).activeTab!.saveStatus,
          KbSaveStatus.offlineQueued,
        );
      },
    );

    test(
      'edits typed during reconnect survive the offline draft acknowledgement',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 30),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final tab = (await notifier.openNote(path))!;
        final started = Completer<void>();
        final release = Completer<void>();
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbNoteUpdate && !started.isCompleted) {
            started.complete();
            await release.future;
          }
          h.server.handleRequest(req, t);
        };
        await notifier.offlineCache.enqueueDraft(
          KbPendingDraft(
            hostId: h.hostId,
            kbId: tab.kbId,
            relPath: path,
            baseRevision: tab.baseRevision,
            baseSha256: tab.note.contentSha256,
            rawContent: '离线输入',
            queuedAtIso: '2026-12-14T10:00:00Z',
          ),
        );
        await notifier.openNote(path);
        final flushing = notifier.flushPendingDrafts();
        await started.future;
        notifier.editTabContent(tab.key, '离线输入，重连后继续输入');
        release.complete();
        await flushing;
        final latest = h.container.read(kbProvider).activeTab!;
        expect(latest.workingRawContent, '离线输入，重连后继续输入');
        expect(latest.baseRevision, 2);
        expect(latest.isDirty, isTrue);
        expect(
          h.server.lastNoteUpdateParams!['expectedSha256'],
          tab.note.contentSha256,
        );
        expect(await notifier.saveTabNow(tab.key), isTrue);
        expect(
          h.server.notesByKb['kb_arch']![path]!.rawContent,
          latest.workingRawContent,
        );
        expect(notifier.offlineCache.pendingDrafts, isEmpty);
      },
    );

    test(
      'late search results do not replace the newer query or another library',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final started = Completer<void>();
        final release = Completer<void>();
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbSearch && !started.isCompleted) {
            started.complete();
            await release.future;
          }
          h.server.handleRequest(req, t);
        };
        final slow = notifier.searchNotes(text: '分库 WAL');
        await started.future;
        await notifier.searchNotes(text: 'arch-diagram');
        final current = h.container
            .read(kbProvider)
            .searchHits
            .map((hit) => hit.note.relPath)
            .toList();
        release.complete();
        await slow;
        final after = h.container.read(kbProvider);
        expect(after.searchQueryText, 'arch-diagram');
        expect(after.searchHits.map((hit) => hit.note.relPath), current);
        await notifier.selectKb(after.kbs.last.id);
        expect(h.container.read(kbProvider).searchHits, isEmpty);
        expect(h.container.read(kbProvider).isSearching, isFalse);
      },
    );

    test(
      'offline search finds cached paths and combines nested tags with text',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        await notifier.openNote('engineering/架构决策.md');
        await notifier.openNote('engineering/存储设计.md');
        await h.container.read(connectionProvider.notifier).disconnect();
        await notifier.searchNotes(text: 'engineering/架构决策.md');
        expect(
          h.container.read(kbProvider).searchHits.single.note.title,
          '架构决策',
        );
        await notifier.searchNotes(text: '架构 #architecture');
        expect(
          h.container.read(kbProvider).searchHits.single.note.title,
          '架构决策',
        );
        await notifier.searchNotes(text: '架构 #缺失标签');
        expect(h.container.read(kbProvider).searchHits, isEmpty);
      },
    );

    test(
      'mentions only use global or explicitly mounted libraries on the destination host',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final kb = h.container.read(kbProvider);
        expect(kb.canMention('kb_arch', h.hostId, null), isTrue);
        expect(kb.canMention('kb_arch', 'another-host', 'p'), isFalse);
        expect(kb.canMention('kb_docs', h.hostId, null), isFalse);
        expect(kb.canMention('kb_docs', h.hostId, 'p'), isFalse);
        final mounted = KbSummary.fromJson({
          ...kb.kbs.last.toJson(),
          'mountedProjects': [
            {'projectId': 'p', 'mountedAt': '2026-12-14T11:00:00Z'},
          ],
        });
        final withMount = kb.copyWith(kbs: [mounted]);
        expect(withMount.canMention('kb_docs', h.hostId, 'p'), isTrue);
        expect(withMount.canMention('kb_docs', h.hostId, 'other'), isFalse);
        expect(withMount.canMention('kb_docs', 'another-host', 'p'), isFalse);
      },
    );

    test(
      'ambiguous wikilinks never open an arbitrary note and paths keep their aliases',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final records = h.server.notesByKb['kb_arch']!;
        for (final path in ['adr/指南.md', 'manuals/指南.md']) {
          records[path] = FakeKbNoteRecord(
            kbId: 'kb_arch',
            relPath: path,
            title: '指南',
            rawContent: '## 说明\n$path',
          );
        }
        await notifier.refreshTree();
        final start = await notifier.openNote('engineering/架构决策.md');
        expect(await notifier.openWikilinkTarget('指南'), isNull);
        expect(h.container.read(kbProvider).activeTabKey, start!.key);
        expect(h.container.read(kbProvider).errorMessage, contains('同名'));
        final exact = await notifier.openWikilinkTarget('manuals/指南#说明|使用说明');
        expect(exact!.relPath, 'manuals/指南.md');
        expect((await notifier.openWikilinkTarget('#说明'))?.key, exact.key);
      },
    );

    test(
      'retry after a rejected property patch keeps the intended status',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final tab = (await notifier.openNote('engineering/架构决策.md'))!;
        h.transport.onRequest = (req, t) {
          if (req.method == RpcMethods.kbNoteUpdate) {
            t.respondFailure(
              req.id,
              code: ErrorCode.internalError,
              message: '保存失败',
            );
          } else {
            h.server.handleRequest(req, t);
          }
        };
        expect(
          await notifier.updateTabProperties(
            tab.key,
            propertiesPatch: const {'status': 'accepted'},
          ),
          isFalse,
        );
        h.server.attach(h.transport);
        expect(await notifier.saveTabNow(tab.key), isTrue);
        expect(h.server.lastNoteUpdateParams!['properties'], {
          'status': 'accepted',
        });
        final latest = h.container.read(kbProvider).activeTab!;
        expect(latest.workingProperties['status'], 'accepted');
        expect(latest.isDirty, isFalse);
      },
    );

    test(
      'typing while saving a property keeps the acknowledged frontmatter',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(seconds: 10),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        const path = 'engineering/架构决策.md';
        final tab = (await notifier.openNote(path))!;
        final record = h.server.notesByKb['kb_arch']![path]!;
        final started = Completer<void>();
        final released = Completer<void>();
        h.transport.onRequest = (req, t) async {
          if (req.method == RpcMethods.kbNoteUpdate && !started.isCompleted) {
            started.complete();
            await released.future;
            record.properties = {...record.properties, 'status': 'accepted'};
            record.rawContent = record.rawContent.replaceFirst(
              'status: invalid_option',
              'status: accepted',
            );
            record.revision++;
            t.respondSuccess(
              req.id,
              KbNoteUpdateResult(note: record.toDetail()).toJson(),
            );
          } else {
            h.server.handleRequest(req, t);
          }
        };
        final updating = notifier.updateTabProperties(
          tab.key,
          propertiesPatch: const {'status': 'accepted'},
        );
        await started.future;
        notifier.editTabContent(tab.key, '${tab.workingRawContent}\n最新输入');
        released.complete();
        expect(await updating, isTrue);
        expect(await notifier.saveTabNow(tab.key), isTrue);
        expect(record.rawContent, contains('status: accepted'));
        expect(record.rawContent, endsWith('最新输入'));
      },
    );

    test(
      'debounced autosave carries baseRevision and CONFLICT opens resolution without silent overwrite',
      () async {
        final h = await createConnectedHarness(
          fixedClock: DateTime(2026, 12, 7, 15, 22),
        );
        addTearDown(h.container.dispose);

        final notifier = h.container.read(kbProvider.notifier);
        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab!.baseRevision, equals(1));

        // 1. Clean debounced autosave increments revision from 1 -> 2.
        notifier.editTabContent(tab.key, '# 架构决策\n\n第一次自动保存');
        expect(
          h.container.read(kbProvider).activeTab!.saveStatus,
          KbSaveStatus.dirty,
        );
        await Future<void>.delayed(const Duration(milliseconds: 90));
        expect(
          h.container.read(kbProvider).activeTab!.saveStatus,
          KbSaveStatus.saved,
        );
        expect(h.container.read(kbProvider).activeTab!.baseRevision, equals(2));

        // 2. Simulate concurrent Desktop edit advancing host revision 2 -> 3.
        final hostRecord =
            h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        hostRecord.rawContent = '# 架构决策\n\n桌面端最新改动 r3';
        hostRecord.revision = 3;

        // 3. Mobile edits based on r2 and saves -> MUST hit CONFLICT and NEVER silently overwrite!
        notifier.editTabContent(tab.key, '# 架构决策\n\n手机端冲突改动');
        final ok = await notifier.saveTabNow(tab.key);
        expect(ok, isFalse);
        expect(hostRecord.rawContent, equals('# 架构决策\n\n桌面端最新改动 r3'));

        final conflictedTab = h.container.read(kbProvider).activeTab!;
        expect(conflictedTab.saveStatus, equals(KbSaveStatus.conflict));
        expect(conflictedTab.activeConflict, isNotNull);
        expect(conflictedTab.activeConflict!.expectedRevision, equals(2));
        expect(conflictedTab.activeConflict!.currentRevision, equals(3));

        // 4. Resolve via Save-As-Copy -> saves `原名 (冲突 2026-12-07 15-22).md` and adopts remote r3!
        final copyTab = await notifier.resolveConflictSaveAsCopy(tab.key);
        expect(copyTab, isNotNull);
        expect(
          copyTab!.relPath,
          equals('engineering/架构决策 (冲突 2026-12-07 15-22).md'),
        );
        expect(copyTab.workingRawContent, contains('手机端冲突改动'));

        final origTab = h.container
            .read(kbProvider)
            .findTab('kb_arch', 'engineering/架构决策.md')!;
        expect(origTab.baseRevision, equals(3));
        expect(origTab.workingRawContent, contains('桌面端最新改动 r3'));
        expect(origTab.isDirty, isFalse);

        // 5. Also verify Keep-Local resolution on a second conflict.
        hostRecord.rawContent = '# 架构决策\n\n桌面端改动 r4';
        hostRecord.revision = 4;
        notifier.editTabContent(origTab.key, '# 架构决策\n\n手机端决定保留本地');
        expect(await notifier.saveTabNow(origTab.key), isFalse);
        expect(
          h.container
              .read(kbProvider)
              .findTab('kb_arch', 'engineering/架构决策.md')!
              .saveStatus,
          equals(KbSaveStatus.conflict),
        );
        expect(await notifier.resolveConflictKeepLocal(origTab.key), isTrue);
        expect(hostRecord.revision, equals(5));
        expect(hostRecord.rawContent, contains('手机端决定保留本地'));
      },
    );

    test(
      'real-time kb.noteChanged hot-reloads clean tab and preserves unsaved edits on dirty tab',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);

        final notifier = h.container.read(kbProvider.notifier);
        final tab = await notifier.openNote('engineering/架构决策.md');
        final initialReloadVer = tab!.editorReloadVersion;

        // Remote edit while tab is clean -> live hot-reload!
        final hostRecord =
            h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        hostRecord.rawContent = '# 架构决策\n\n外部编辑器实时热刷新内容';
        hostRecord.revision = 2;
        h.transport.deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'external_fs',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.external,
            noteKey: hostRecord.noteKey,
            relPath: hostRecord.relPath,
            revision: 2,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 40));

        final hotReloaded = h.container.read(kbProvider).activeTab!;
        expect(hotReloaded.baseRevision, equals(2));
        expect(hotReloaded.workingRawContent, contains('外部编辑器实时热刷新内容'));
        expect(hotReloaded.editorReloadVersion, greaterThan(initialReloadVer));

        // Now dirty the tab locally and receive another remote update -> MUST NOT clobber!
        notifier.editTabContent(tab.key, '# 架构决策\n\n本地未保存编辑');
        hostRecord.rawContent = '# 架构决策\n\n远端 r3 变更';
        hostRecord.revision = 3;
        h.transport.deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'user_desktop',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.updated,
            noteKey: hostRecord.noteKey,
            relPath: hostRecord.relPath,
            revision: 3,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 25));

        final dirtyTab = h.container.read(kbProvider).activeTab!;
        expect(dirtyTab.workingRawContent, contains('本地未保存编辑'));
        expect(dirtyTab.hasPendingRemoteUpdate, isTrue);
        expect(dirtyTab.remotePendingRevision, equals(3));
      },
    );

    test(
      'offline read cache stays readable when disconnected and reconnect conflict auto-saves conflict copy with zero data loss',
      () async {
        final h = await createConnectedHarness(
          fixedClock: DateTime(2026, 12, 7, 16, 40),
        );
        addTearDown(h.container.dispose);

        final notifier = h.container.read(kbProvider.notifier);

        // 1. Open note online -> automatically cached in KbOfflineCache.
        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab, isNotNull);
        await notifier.closeTab(tab!.key);

        // 2. Disconnect host!
        await h.container.read(connectionProvider.notifier).disconnect();
        await Future<void>.delayed(const Duration(milliseconds: 30));
        expect(h.container.read(kbProvider).isOnline, isFalse);

        // 3. Re-open note while offline -> served cleanly from offline read cache!
        final offlineTab = await notifier.openNote('engineering/架构决策.md');
        expect(offlineTab, isNotNull);
        expect(offlineTab!.isOfflineCached, isTrue);
        expect(offlineTab.workingRawContent, contains('架构决策'));

        // 4. Edit while offline -> enqueues pending draft with baseRevision = 1!
        notifier.editTabContent(offlineTab.key, '# 架构决策\n\n地铁离线编辑的宝贵草稿');
        await Future<void>.delayed(const Duration(milliseconds: 30));
        expect(h.container.read(kbProvider).pendingDraftCount, equals(1));
        expect(
          h.container.read(kbProvider).activeTab!.saveStatus,
          equals(KbSaveStatus.offlineQueued),
        );

        // 5. Meanwhile, remote note advances to revision 2 on the Host!
        final hostRecord =
            h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        hostRecord.rawContent = '# 架构决策\n\n主机已更新到 r2';
        hostRecord.revision = 2;

        // 6. Reconnect to Host -> pending draft auto-flushes, hits CONFLICT,
        //    and auto-saves as `engineering/架构决策 (冲突 2026-12-07 16-40).md`!
        await h.container
            .read(connectionProvider.notifier)
            .connectToHost(h.hostId);
        await Future<void>.delayed(const Duration(milliseconds: 100));

        final afterReconnect = h.container.read(kbProvider);
        expect(afterReconnect.isOnline, isTrue);
        expect(afterReconnect.pendingDraftCount, equals(0));
        expect(afterReconnect.conflictCopyNotices, hasLength(1));

        const expectedCopyPath = 'engineering/架构决策 (冲突 2026-12-07 16-40).md';
        expect(
          afterReconnect.conflictCopyNotices.single.conflictCopyRelPath,
          equals(expectedCopyPath),
        );
        // Zero data loss: both host r2 AND offline draft copy exist intact!
        expect(
          h.server.notesByKb['kb_arch']![expectedCopyPath]?.rawContent,
          contains('地铁离线编辑的宝贵草稿'),
        );
        expect(hostRecord.rawContent, equals('# 架构决策\n\n主机已更新到 r2'));
      },
    );

    test(
      'chunked asset upload & download strictly honor 32 KiB cap and ifNoneMatchSha256 LRU cache hit',
      () async {
        final h = await createConnectedHarness(assetMaxBytes: 150 * 1024);
        addTearDown(h.container.dispose);

        final notifier = h.container.read(kbProvider.notifier);

        // 1. Upload 75 KiB binary asset -> MUST split into 3 chunks (<= 32768 B each).
        final uploadBytes = Uint8List.fromList(
          List<int>.generate(75 * 1024, (i) => (i * 31) & 0xff),
        );
        final expectedSha = kbSha256Hex(uploadBytes);
        final uploaded = await notifier.uploadAssetBytes(
          kbId: 'kb_arch',
          fileName: 'diagram-large.png',
          mimeType: 'image/png',
          bytes: uploadBytes,
        );
        expect(uploaded, isNotNull);
        expect(uploaded!.relPath, equals('assets/diagram-large.png'));
        expect(uploaded.sha256, equals(expectedSha));
        expect(h.server.uploadChunks, hasLength(3));
        expect(h.server.uploadChunks[0].offset, equals(0));
        expect(h.server.uploadChunks[0].isFinal, isFalse);
        expect(h.server.uploadChunks[1].offset, equals(32768));
        expect(h.server.uploadChunks[1].isFinal, isFalse);
        expect(h.server.uploadChunks[2].offset, equals(65536));
        expect(h.server.uploadChunks[2].isFinal, isTrue);

        // 2. Fetch another 70 KiB asset from Host -> downloads in 3 chunks & caches by SHA-256.
        final remoteAsset = Uint8List.fromList(
          List<int>.generate(70 * 1024, (i) => (i * 17 + 5) & 0xff),
        );
        final remoteSha = kbSha256Hex(remoteAsset);
        h.server.assetsByKb['kb_arch']!['assets/spec.png'] = remoteAsset;

        final firstFetch = await notifier.fetchAssetBytes(
          kbId: 'kb_arch',
          relPath: 'assets/spec.png',
        );
        expect(firstFetch, isNotNull);
        expect(firstFetch!.fromCache, isFalse);
        expect(firstFetch.bytes, equals(remoteAsset));
        expect(h.server.readChunks, hasLength(3));
        for (final req in h.server.readChunks) {
          expect(
            req.maxBytes,
            lessThanOrEqualTo(KbConstants.assetMaxChunkBytes),
          );
        }

        // 3. Re-fetch same asset -> passes ifNoneMatchSha256, Host responds notModified=true!
        h.server.readChunks.clear();
        final secondFetch = await notifier.fetchAssetBytes(
          kbId: 'kb_arch',
          relPath: 'assets/spec.png',
        );
        expect(secondFetch, isNotNull);
        expect(secondFetch!.fromCache, isTrue);
        expect(secondFetch.bytes, equals(remoteAsset));
        expect(h.server.readChunks, hasLength(1));
        expect(h.server.readChunks.single.ifNoneMatchSha256, equals(remoteSha));
      },
    );

    test(
      'clearing noteType sends properties:{"type": null} to delete YAML type key on live host',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);

        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab, isNotNull);
        expect(tab!.workingNoteType, equals('adr'));

        final ok = await notifier.updateTabProperties(
          tab.key,
          propertiesPatch: const <String, Object?>{},
          noteType: '',
        );
        expect(ok, isTrue);

        // Wire payload MUST include properties: {"type": null} and omit noteType.
        final wire = h.server.lastNoteUpdateParams;
        expect(wire, isNotNull);
        expect(wire!['noteType'], isNull);
        final wireProps = wire['properties'] as Map<String, Object?>?;
        expect(wireProps, isNotNull);
        expect(wireProps!.containsKey('type'), isTrue);
        expect(wireProps['type'], isNull);

        // Both Host record and client tab clear noteType cleanly.
        expect(
          h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.noteType,
          isNull,
        );
        expect(h.container.read(kbProvider).activeTab?.workingNoteType, isNull);
        expect(
          h.container
              .read(kbProvider)
              .activeTab
              ?.workingProperties
              .containsKey('type'),
          isFalse,
        );
      },
    );

    test(
      'offline draft flush suppresses own-echo kb.noteChanged notifications while still flagging genuine third-party updates',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);

        // 1. Open note online, then disconnect and edit offline.
        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab, isNotNull);
        final initialRev = tab!.baseRevision;

        await h.container.read(connectionProvider.notifier).disconnect();
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(h.container.read(kbProvider).isOnline, isFalse);

        notifier.editTabContent(tab.key, '# 架构决策\n\n离线编辑待联网同步');
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(h.container.read(kbProvider).pendingDraftCount, equals(1));

        // 2. Enable real live-host own-echo notification during kb.note.update
        //    and reconnect so flushPendingDrafts() auto-runs.
        h.server.emitOwnEchoOnUpdate = true;
        await h.container
            .read(connectionProvider.notifier)
            .connectToHost(h.hostId);
        await Future<void>.delayed(const Duration(milliseconds: 80));

        final flushedRev = initialRev + 1;
        final afterFlush = h.container.read(kbProvider).activeTab!;
        expect(h.container.read(kbProvider).pendingDraftCount, equals(0));
        expect(afterFlush.baseRevision, equals(flushedRev));
        expect(afterFlush.isDirty, isFalse);
        // Own-echo arrived during in-flight write -> MUST NOT flash stale banner!
        expect(afterFlush.hasPendingRemoteUpdate, isFalse);
        expect(afterFlush.remotePendingRevision, isNull);

        // 3. Even a late own-echo arriving after flush finishes MUST be ignored!
        h.latestTransport().deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'user_mobile',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.updated,
            noteKey: afterFlush.note.summary.noteKey,
            relPath: 'engineering/架构决策.md',
            revision: flushedRev,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 30));
        expect(
          h.container.read(kbProvider).activeTab!.hasPendingRemoteUpdate,
          isFalse,
        );

        // 4. A genuine third-party update (flushedRev + 1) while dirty STILL alerts!
        notifier.editTabContent(tab.key, '# 架构决策\n\n新的本地未保存编辑');
        h.latestTransport().deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'user_desktop',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.updated,
            noteKey: afterFlush.note.summary.noteKey,
            relPath: 'engineering/架构决策.md',
            revision: flushedRev + 1,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 30));
        final withThirdParty = h.container.read(kbProvider).activeTab!;
        expect(withThirdParty.hasPendingRemoteUpdate, isTrue);
        expect(withThirdParty.remotePendingRevision, equals(flushedRev + 1));
      },
    );

    test('从视图新建笔记遵守类型目录，显式目录优先，名称自动避让', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      h.server.typesByKb['kb_arch'] = const <KbNoteType>[
        KbNoteType(
          name: '发布任务',
          slug: 'task',
          schemaVersion: 1,
          defaultFolder: '任务',
          defaultTemplate: 'task',
        ),
      ];
      await notifier.selectKb('kb_arch', forceReload: true);
      final first = await notifier.createBlankNote(
        noteType: 'task',
        tags: const ['发布'],
      );
      expect(first?.relPath, '任务/未命名.md');
      expect(h.server.lastNoteCreateParams?['noteType'], 'task');
      expect(h.server.lastNoteCreateParams?['tags'], ['发布']);
      final second = await notifier.createBlankNote(noteType: 'task');
      expect(second?.relPath, '任务/未命名 2.md');
      final override = await notifier.createBlankNote(
        noteType: 'task',
        folderPrefix: '工作/在办',
      );
      expect(override?.relPath, '工作/在办/未命名.md');
    });

    test(
      'createBlankNote deduplicates 未命名.md with empty body & zero YAML, and renameTabInlineTitle refactors backlinks cleanly',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);

        // 1. First blank note -> `未命名.md` with empty body, no YAML/type/title.
        final first = await notifier.createBlankNote();
        expect(first, isNotNull);
        expect(first!.relPath, equals('未命名.md'));
        expect(first.title, equals('未命名'));
        expect(first.workingRawContent, isEmpty);
        expect(first.hasVisibleProperties, isFalse);
        expect(h.server.lastNoteCreateParams?['title'], isNull);
        expect(h.server.lastNoteCreateParams?['noteType'], isNull);
        expect(h.server.lastNoteCreateParams?['body'], equals(''));

        // 2. Second blank note -> deduplicates cleanly to `未命名 2.md`.
        final second = await notifier.createBlankNote();
        expect(second, isNotNull);
        expect(second!.relPath, equals('未命名 2.md'));
        expect(second.title, equals('未命名 2'));

        // 3. Inline Title rename on `engineering/存储设计.md` preserves folder,
        //    commits kb.note.rename, and auto-refactors backlinks in `架构决策.md`!
        final designTab = await notifier.openNote('engineering/存储设计.md');
        expect(designTab, isNotNull);
        final renamed = await notifier.renameTabInlineTitle(
          designTab!.key,
          '本地存储方案',
        );
        expect(renamed, isNotNull);
        expect(renamed!.note.summary.relPath, equals('engineering/本地存储方案.md'));
        expect(renamed.updatedBacklinks, greaterThanOrEqualTo(1));
        expect(
          h.container.read(kbProvider).activeTab?.relPath,
          equals('engineering/本地存储方案.md'),
        );
        expect(h.container.read(kbProvider).activeTab?.title, equals('本地存储方案'));
        expect(
          h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.rawContent,
          contains('engineering/本地存储方案'),
        );
      },
    );

    test(
      'remote delete closes clean tab & recreating/renaming to the same filename never hits false r3 vs r2 conflict',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);

        // 1. Create `移动端速记.md` and bump to r3 (stays open in state.openTabs).
        final orig = await notifier.createNote(relPath: '移动端速记.md', body: 'v1');
        expect(orig, isNotNull);
        notifier.editTabContent(orig!.key, 'v2');
        expect(await notifier.saveTabNow(orig.key), isTrue);
        notifier.editTabContent(orig.key, 'v3');
        expect(await notifier.saveTabNow(orig.key), isTrue);
        expect(h.container.read(kbProvider).activeTab!.baseRevision, equals(3));

        // 2. Host deletes `移动端速记.md` externally and pushes `kb.noteChanged(deleted)`.
        final deletedNoteKey =
            h.server.notesByKb['kb_arch']!['移动端速记.md']!.noteKey;
        h.server.notesByKb['kb_arch']!.remove('移动端速记.md');
        h.latestTransport().deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'external_fs',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.deleted,
            noteKey: deletedNoteKey,
            relPath: '移动端速记.md',
            revision: 4,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 30));

        // Clean zombie tab must be closed & offline cache cleared.
        expect(
          h.container.read(kbProvider).findTab('kb_arch', '移动端速记.md'),
          isNull,
        );
        expect(
          notifier.offlineCache.readCachedNote('kb_arch', '移动端速记.md'),
          isNull,
        );

        // 3. Create blank `未命名.md` (r1) -> Inline Title rename to `移动端速记` (r2)
        //    -> type body -> save cleanly with ZERO version conflict!
        final blank = await notifier.createBlankNote();
        expect(blank, isNotNull);
        expect(blank!.relPath, equals('未命名.md'));
        expect(blank.baseRevision, equals(1));

        final renamed = await notifier.renameTabInlineTitle(blank.key, '移动端速记');
        expect(renamed, isNotNull);
        expect(renamed!.note.summary.relPath, equals('移动端速记.md'));
        expect(renamed.note.summary.revision, equals(2));

        final activeAfterRename = h.container.read(kbProvider).activeTab!;
        expect(activeAfterRename.relPath, equals('移动端速记.md'));
        expect(activeAfterRename.baseRevision, equals(2));
        expect(
          h.container
              .read(kbProvider)
              .openTabs
              .where((t) => t.key == activeAfterRename.key)
              .length,
          equals(1),
        );

        notifier.editTabContent(activeAfterRename.key, '重新创建后的正文内容');
        final saved = await notifier.saveTabNow(activeAfterRename.key);
        expect(saved, isTrue);
        final finalTab = h.container.read(kbProvider).activeTab!;
        expect(finalTab.saveStatus, equals(KbSaveStatus.saved));
        expect(finalTab.activeConflict, isNull);
        expect(finalTab.baseRevision, equals(3));
      },
    );

    test(
      'tab file operations target their own library after switching',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final first = (await notifier.createNote(
          relPath: 'overview.md',
          body: '原库内容',
        ))!;
        await notifier.selectKb('kb_docs');
        final second = (await notifier.openNote('overview.md'))!;
        notifier.activateTab(first.key);
        final renamed = await notifier.renameTabInlineTitle(first.key, '原库笔记');
        expect(renamed?.note.body, '原库内容');
        expect(
          h.server.notesByKb['kb_docs']!['overview.md']!.rawContent,
          second.workingRawContent,
        );
        expect(h.container.read(kbProvider).activeKbId, 'kb_arch');
        await notifier.closeTab('kb_arch::原库笔记.md');
        expect(h.container.read(kbProvider).activeKbId, 'kb_docs');
        expect(h.container.read(kbProvider).activeTab?.key, second.key);
      },
    );

    test('delete rejects a dirty note before any request is sent', () async {
      final h = await createConnectedHarness(
        debounce: const Duration(minutes: 1),
      );
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      final tab = (await notifier.openNote('engineering/架构决策.md'))!;
      notifier.editTabContent(tab.key, '未提交改动');
      expect(await notifier.deleteNote(tab.relPath), isFalse);
      expect(h.server.invokedMethods, isNot(contains(RpcMethods.kbNoteDelete)));
      expect(
        h.container.read(kbProvider).activeTab?.workingRawContent,
        '未提交改动',
      );
    });

    test('delete acknowledgement never drops input typed during RPC', () async {
      final h = await createConnectedHarness(
        debounce: const Duration(minutes: 1),
      );
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      final tab = (await notifier.openNote('engineering/架构决策.md'))!;
      final started = Completer<void>();
      final release = Completer<void>();
      h.transport.onRequest = (req, t) async {
        if (req.method == RpcMethods.kbNoteDelete) {
          started.complete();
          await release.future;
        }
        h.server.handleRequest(req, t);
      };
      final result = notifier.deleteNote(tab.relPath);
      await started.future;
      notifier.editTabContent(tab.key, '刚输入的新段落');
      release.complete();
      await result;
      final app = h.container.read(kbProvider);
      expect(app.activeTab?.workingRawContent, '刚输入的新段落');
      expect(app.activeTab?.isDirty, isTrue);
      expect(app.pendingDrafts[tab.key]?.rawContent, '刚输入的新段落');
    });

    test(
      'rename flushes pending text and inherits the host link preference',
      () async {
        final h = await createConnectedHarness(
          debounce: const Duration(minutes: 1),
        );
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final tab = (await notifier.openNote('engineering/架构决策.md'))!;
        KbNoteRenameParams? seen;
        h.transport.onRequest = (req, t) {
          if (req.method == RpcMethods.kbNoteRename) {
            seen = KbNoteRenameParams.fromJson(
              req.params! as Map<String, Object?>,
            );
          }
          h.server.handleRequest(req, t);
        };
        notifier.editTabContent(tab.key, '写完改名');
        final result = await notifier.renameTabInlineTitle(tab.key, '架构方案');
        expect(result?.note.body, '写完改名');
        expect(seen?.baseRevision, 2);
        expect(seen?.updateLinks, isNull);
        expect(h.container.read(kbProvider).activeTab?.isDirty, isFalse);
      },
    );

    test(
      'data views and nested tags follow every cursor and discard duplicate rows',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);
        final records = h.server.notesByKb['kb_arch']!.values.toList();
        final view = h.server.viewsByKb['kb_arch']!.first;
        final seen = <String?>[];
        h.transport.onRequest = (req, t) {
          if (req.method == RpcMethods.kbViewQuery) {
            final params = KbViewQueryParams.fromJson(
              req.params! as Map<String, Object?>,
            );
            seen.add(params.cursor);
            final rows = [
              for (final note
                  in params.cursor == null ? records.take(1) : records)
                KbViewRow(
                  note: note.toSummary(),
                  values: const <String, Object?>{},
                ),
            ];
            t.respondSuccess(
              req.id,
              KbViewQueryResult(
                columns: view.columns,
                rows: rows,
                groups: [
                  KbViewGroup(
                    key: 'all',
                    label: '全部',
                    rows: rows,
                    totalCount: 2,
                  ),
                ],
                totalCount: 2,
                nextCursor: params.cursor == null ? 'off:1' : null,
              ).toJson(),
            );
            return;
          }
          if (req.method == RpcMethods.kbSearch) {
            final params = KbSearchParams.fromJson(
              req.params! as Map<String, Object?>,
            );
            final first = params.query.cursor == null;
            t.respondSuccess(
              req.id,
              KbSearchResult(
                totalCount: 2,
                nextCursor: first ? 'off:1' : null,
                hits: [
                  for (final note in first ? records.take(1) : records)
                    KbSearchHit(
                      kbId: 'kb_arch',
                      note: note.toSummary(),
                      score: 1,
                    ),
                ],
              ).toJson(),
            );
            return;
          }
          h.server.handleRequest(req, t);
        };
        final all = await notifier.queryCompleteDataView(
          kbId: 'kb_arch',
          view: view,
        );
        expect(seen, [null, 'off:1']);
        expect(all?.rows, hasLength(2));
        expect(all?.groups.single.rows, hasLength(2));
        await notifier.selectKb('kb_arch', forceReload: true);
        expect(h.container.read(kbProvider).tagCounts['storage'], 2);
        expect(h.container.read(kbProvider).tagCounts['architecture'], 1);
      },
    );

    test('bookmarks and open tabs follow rename and remote rollback', () async {
      final h = await createConnectedHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      const from = 'engineering/架构决策.md';
      const to = 'decisions/架构.md';
      await notifier.openNote(from);
      expect(h.container.read(kbProvider).isBookmarked(from), isTrue);

      final renamed = await notifier.renameNote(
        fromRelPath: from,
        toRelPath: to,
      );
      expect(renamed, isNotNull);
      final afterRename = h.container.read(kbProvider);
      expect(afterRename.isBookmarked(from), isFalse);
      expect(afterRename.isBookmarked(to), isTrue);
      expect(afterRename.activeTab?.relPath, to);

      // Plain Markdown may keep the same revision after restoring its old path.
      final notes = h.server.notesByKb['kb_arch']!;
      final restored = notes.remove(to)!..relPath = from;
      notes[from] = restored;
      h.server.bookmarksByKb['kb_arch'] = const [
        KbBookmarkItem(kind: 'note', target: from, title: '架构决策'),
      ];
      h.latestTransport().deliverNotification(
        RpcNotifications.kbNoteChanged,
        KbNoteChangedParams(
          actor: 'user_desktop',
          kbId: 'kb_arch',
          kind: KbNoteChangeKind.restored,
          noteKey: restored.noteKey,
          previousRelPath: to,
          relPath: from,
          revision: restored.revision,
        ).toJson(),
      );
      await Future<void>.delayed(const Duration(milliseconds: 40));
      final afterRollback = h.container.read(kbProvider);
      expect(afterRollback.isBookmarked(from), isTrue);
      expect(afterRollback.isBookmarked(to), isFalse);
      expect(afterRollback.activeTab?.relPath, from);
      expect(afterRollback.findTab('kb_arch', to), isNull);
    });

    test(
      'renameNote deduplicates pre-existing dirty/zombie tab with same target key & suppresses own rename echo while typing',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);
        final notifier = h.container.read(kbProvider.notifier);

        // 1. Open `移动端速记.md` at r3 and leave it dirty so remote delete
        //    preserves unsaved edits instead of silently dropping them.
        final orig = await notifier.createNote(relPath: '移动端速记.md', body: 'v1');
        notifier.editTabContent(orig!.key, 'v2');
        expect(await notifier.saveTabNow(orig.key), isTrue);
        notifier.editTabContent(orig.key, 'v3');
        expect(await notifier.saveTabNow(orig.key), isTrue);
        notifier.editTabContent(orig.key, 'v3 unsaved local edit');

        final deletedNoteKey =
            h.server.notesByKb['kb_arch']!['移动端速记.md']!.noteKey;
        h.server.notesByKb['kb_arch']!.remove('移动端速记.md');
        h.latestTransport().deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'external_fs',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.deleted,
            noteKey: deletedNoteKey,
            relPath: '移动端速记.md',
            revision: 4,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 30));

        // Dirty tab is kept with remote warning (no silent data loss).
        final dirtyZombie = h.container
            .read(kbProvider)
            .findTab('kb_arch', '移动端速记.md');
        expect(dirtyZombie, isNotNull);
        expect(dirtyZombie!.isDirty, isTrue);
        expect(dirtyZombie.hasPendingRemoteUpdate, isTrue);
        expect(dirtyZombie.baseRevision, equals(3));

        // 2. Create blank `未命名.md` (r1) & rename to `移动端速记` (r2):
        //    `renameNote` MUST deduplicate the stale `r3` tab!
        final blank = await notifier.createBlankNote();
        expect(blank, isNotNull);
        final renamed = await notifier.renameTabInlineTitle(
          blank!.key,
          '移动端速记',
        );
        expect(renamed, isNotNull);

        final openMatching = h.container
            .read(kbProvider)
            .openTabs
            .where((t) => t.relPath == '移动端速记.md')
            .toList();
        expect(openMatching.length, equals(1));
        expect(openMatching.single.baseRevision, equals(2));
        final copy = h.container.read(kbProvider).conflictCopyNotices.last;
        expect(
          h.server.notesByKb['kb_arch']![copy.conflictCopyRelPath]!.rawContent,
          'v3 unsaved local edit',
        );

        // 3. Immediately start typing on line 1 while host echoes own rename:
        //    must NOT falsely trigger `hasPendingRemoteUpdate`.
        notifier.editTabContent(openMatching.single.key, '刚刚开始输入正文');
        h.latestTransport().deliverNotification(
          RpcNotifications.kbNoteChanged,
          KbNoteChangedParams(
            actor: 'user_mobile',
            kbId: 'kb_arch',
            kind: KbNoteChangeKind.renamed,
            noteKey: renamed!.note.summary.noteKey,
            previousRelPath: '未命名.md',
            relPath: '移动端速记.md',
            revision: 2,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 30));
        final typingTab = h.container.read(kbProvider).activeTab!;
        expect(typingTab.hasPendingRemoteUpdate, isFalse);
        expect(typingTab.workingRawContent, equals('刚刚开始输入正文'));

        // 4. Autosave / manual save succeeds cleanly against host r2 -> r3!
        expect(await notifier.saveTabNow(typingTab.key), isTrue);
        final savedTab = h.container.read(kbProvider).activeTab!;
        expect(savedTab.saveStatus, equals(KbSaveStatus.saved));
        expect(savedTab.activeConflict, isNull);
        expect(savedTab.baseRevision, equals(3));
      },
    );

    test(
      'Slice 7: desktop kb.importExternal triggers kb.changed -> Mobile auto-refreshes kb.list with rootPath=null, switches to imported KB, and forbids kb.importExternal',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);

        // 1. Default feature flag is ON in Slice 7.
        expect(h.container.read(kbFeatureEnabledProvider), isTrue);

        // 2. Mobile RPC security guard strictly rejects `kb.importExternal` and
        //    every desktop_only RPC method while allowing mobile-shared `kb.*`.
        expect(
          DesktopOnlyRpcMethods.all,
          contains(DesktopOnlyRpcMethods.kbImportExternal),
        );
        expect(
          RpcMethods.mobileAllowed,
          isNot(contains(DesktopOnlyRpcMethods.kbImportExternal)),
        );
        for (final forbidden in DesktopOnlyRpcMethods.all) {
          expect(
            () => PigcodeKbRpcClient.assertMobileMethodAllowed(forbidden),
            throwsStateError,
            reason: 'Mobile client must reject desktop_only method $forbidden',
          );
        }
        expect(
          () => PigcodeKbRpcClient.assertMobileMethodAllowed(RpcMethods.kbList),
          returnsNormally,
        );

        final notifier = h.container.read(kbProvider.notifier);
        expect(h.container.read(kbProvider).kbs, hasLength(2));
        final kbListCallsBefore = h.server.invokedMethods
            .where((m) => m == RpcMethods.kbList)
            .length;

        // 3. Simulate Desktop running `kb.importExternal` on Host: Host registers
        //    a new KB with notes and broadcasts `kb.changed` (`registered`).
        final importedObsidian = KbSummary(
          createdAt: '2026-12-08T09:00:00Z',
          defaultAgentPolicy: KbAgentPolicy.approvalWrite,
          description: 'Obsidian 导入库',
          globalEnabled: true,
          hasMetaLayer: true,
          hostId: h.hostId,
          id: 'kb_imported_obsidian',
          name: 'Obsidian 工程库',
          noteCount: 2,
          rootPath: '/Users/secret/ObsidianVault',
          trashRetentionDays: 30,
          updatedAt: '2026-12-08T09:00:00Z',
        );
        h.server.kbs.add(importedObsidian);
        h.server.notesByKb['kb_imported_obsidian'] = <String, FakeKbNoteRecord>{
          'welcome.md': FakeKbNoteRecord(
            kbId: 'kb_imported_obsidian',
            relPath: 'welcome.md',
            title: '欢迎使用',
            rawContent: '# 欢迎使用\n\n已从 Obsidian Vault 导入。',
          ),
          'projects/roadmap.md': FakeKbNoteRecord(
            kbId: 'kb_imported_obsidian',
            relPath: 'projects/roadmap.md',
            title: '路线图',
            rawContent: '# 路线图\n\n- [x] 导入验证\n',
          ),
        };

        h.latestTransport().deliverNotification(
          RpcNotifications.kbChanged,
          KbChangedParams(
            kbId: 'kb_imported_obsidian',
            kind: KbChangeKind.registered,
            kb: importedObsidian,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 50));

        // Mobile automatically calls `kb.list`, discovers the imported KB, and redacts `rootPath`.
        final kbListCallsAfter = h.server.invokedMethods
            .where((m) => m == RpcMethods.kbList)
            .length;
        expect(kbListCallsAfter, greaterThan(kbListCallsBefore));

        final refreshedState = h.container.read(kbProvider);
        expect(refreshedState.kbs, hasLength(3));
        final discovered = refreshedState.kbs.firstWhere(
          (kb) => kb.id == 'kb_imported_obsidian',
        );
        expect(discovered.name, equals('Obsidian 工程库'));
        expect(discovered.rootPath, isNull);
        for (final kb in refreshedState.kbs) {
          expect(kb.rootPath, isNull);
        }

        // 4. Switch to imported KB and browse & open imported notes immediately.
        await notifier.selectKb('kb_imported_obsidian');
        expect(
          h.container.read(kbProvider).activeKbId,
          equals('kb_imported_obsidian'),
        );
        expect(h.server.subscribedKbIds, contains('kb_imported_obsidian'));
        expect(h.container.read(kbProvider).totalNotes, equals(2));

        final opened = await notifier.openNote('projects/roadmap.md');
        expect(opened, isNotNull);
        expect(opened!.workingRawContent, contains('导入验证'));

        // 5. Also verify `KbChangeKind.created` triggers automatic `kb.list` refresh.
        final importedNotion = KbSummary(
          createdAt: '2026-12-08T09:10:00Z',
          defaultAgentPolicy: KbAgentPolicy.readOnly,
          description: 'Notion 导出导入库',
          globalEnabled: false,
          hasMetaLayer: true,
          hostId: h.hostId,
          id: 'kb_imported_notion',
          name: 'Notion 归档库',
          noteCount: 0,
          rootPath: '/Users/secret/NotionExport',
          trashRetentionDays: 30,
          updatedAt: '2026-12-08T09:10:00Z',
        );
        h.server.kbs.add(importedNotion);
        h.server.notesByKb['kb_imported_notion'] = <String, FakeKbNoteRecord>{};
        h.latestTransport().deliverNotification(
          RpcNotifications.kbChanged,
          KbChangedParams(
            kbId: 'kb_imported_notion',
            kind: KbChangeKind.created,
            kb: importedNotion,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 50));

        final afterCreated = h.container.read(kbProvider);
        expect(afterCreated.kbs, hasLength(4));
        expect(
          afterCreated.kbs
              .firstWhere((kb) => kb.id == 'kb_imported_notion')
              .rootPath,
          isNull,
        );

        // 6. Confirm ZERO desktop_only RPCs (especially `kb.importExternal`) were ever invoked.
        expect(
          h.server.invokedMethods,
          isNot(contains(DesktopOnlyRpcMethods.kbImportExternal)),
        );
        for (final method in h.server.invokedMethods) {
          expect(DesktopOnlyRpcMethods.all, isNot(contains(method)));
          expect(RpcMethods.mobileAllowed, contains(method));
        }
      },
    );

    test(
      'pending drafts are scoped by hostId on multi-host reconnect and conflict copies preserve properties & noteType',
      () async {
        final store = InMemorySecureStore();
        final localStore = InMemoryKbLocalStore();
        final hostKeyA = await testHostKeyPair(seedByte: 101);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostKeyB = await testHostKeyPair(seedByte: 102);
        final hostIdB = await hostKeyB.fingerprintHex();
        final serverA = FakeKbHostServer(hostId: hostIdA);
        final serverB = FakeKbHostServer(hostId: hostIdB);

        var activeTargetHost = hostIdA;
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) {
            final transport = FakeRpcTransport();
            if (activeTargetHost == hostIdA) {
              serverA.attach(transport);
            } else {
              serverB.attach(transport);
            }
            return FakeHostConnectionDriver(
              transport: transport,
              connectChannel: TransportChannel.lan,
            );
          },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            kbLocalStoreProvider.overrideWithValue(localStore),
            kbAutosaveDebounceProvider.overrideWithValue(
              const Duration(milliseconds: 30),
            ),
            clockProvider.overrideWithValue(
              () => DateTime(2026, 12, 8, 15, 30),
            ),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdA,
              hostName: '主机 A',
              hostPublicKey: hostKeyA.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-a',
            );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdB,
              hostName: '主机 B',
              hostPublicKey: hostKeyB.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-b',
            );

        container.read(kbProvider);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 40));

        final notifier = container.read(kbProvider.notifier);
        final tab = await notifier.openNote('engineering/架构决策.md');
        expect(tab, isNotNull);

        // Disconnect Host A -> edit BOTH properties/noteType AND body offline.
        await container.read(connectionProvider.notifier).disconnect();
        await Future<void>.delayed(const Duration(milliseconds: 25));

        expect(
          await notifier.updateTabProperties(
            tab!.key,
            propertiesPatch: const <String, Object?>{
              'status': 'accepted',
              'owner': 'alice',
            },
            noteType: 'adr',
          ),
          isFalse,
        );
        notifier.editTabContent(tab.key, '# 架构决策\n\n离线编辑正文 + 属性');
        await Future<void>.delayed(const Duration(milliseconds: 25));

        final queuedDraft = notifier.offlineCache.getDraft(
          'kb_arch',
          'engineering/架构决策.md',
        );
        expect(queuedDraft, isNotNull);
        expect(queuedDraft!.hostId, equals(hostIdA));
        expect(queuedDraft.noteType, equals('adr'));
        expect(queuedDraft.properties?['status'], equals('accepted'));
        expect(queuedDraft.properties?['owner'], equals('alice'));

        // Connect to Host B (which ALSO has `kb_arch`): Host A's draft MUST NOT flush to Host B!
        activeTargetHost = hostIdB;
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdB);
        await Future<void>.delayed(const Duration(milliseconds: 50));

        expect(
          serverB.invokedMethods,
          isNot(contains(RpcMethods.kbNoteUpdate)),
        );
        expect(
          notifier.offlineCache.getDraft('kb_arch', 'engineering/架构决策.md'),
          isNull,
        );
        expect(
          notifier.offlineCache
              .forHost(hostIdA)
              .getDraft('kb_arch', 'engineering/架构决策.md'),
          isNotNull,
        );

        final other = await notifier.openNote('engineering/架构决策.md');
        expect(other, isNotNull);
        expect(
          other!.workingRawContent,
          serverB.notesByKb['kb_arch']!['engineering/架构决策.md']!.rawContent,
          reason: '打开主机 B 的同名笔记不能套用主机 A 的草稿',
        );
        expect(other.isDirty, isFalse);
        notifier.editTabContent(other.key, '主机 B 的独立编辑');
        await notifier.saveTabNow(other.key);
        expect(
          serverB.notesByKb['kb_arch']!['engineering/架构决策.md']!.rawContent,
          '主机 B 的独立编辑',
        );
        expect(
          notifier.offlineCache
              .forHost(hostIdA)
              .getDraft('kb_arch', 'engineering/架构决策.md')
              ?.rawContent,
          contains('离线编辑正文'),
        );

        // Advance Host A's note to r2 so reconnect triggers CONFLICT -> conflict copy!
        final remoteA = serverA.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        remoteA.revision = 2;
        remoteA.rawContent = '# 架构决策\n\n主机 A 桌面端远端 r2';

        // Reconnect to Host A -> flushes Host A's draft -> conflict copy preserves properties & noteType!
        activeTargetHost = hostIdA;
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 60));

        const expectedCopyPath = 'engineering/架构决策 (冲突 2026-12-08 15-30).md';
        final copyOnHostA = serverA.notesByKb['kb_arch']![expectedCopyPath];
        expect(copyOnHostA, isNotNull);
        expect(copyOnHostA!.rawContent, contains('离线编辑正文 + 属性'));
        expect(copyOnHostA.noteType, equals('adr'));
        expect(copyOnHostA.properties['status'], equals('accepted'));
        expect(copyOnHostA.properties['owner'], equals('alice'));
        expect(
          notifier.offlineCache.getDraft('kb_arch', 'engineering/架构决策.md'),
          isNull,
        );
      },
    );

    test(
      'uploadAssetBytes catches RPC failures cleanly and surfaces errorMessage without throwing',
      () async {
        final h = await createConnectedHarness();
        addTearDown(h.container.dispose);

        h.server.failAssetUploadMessage = '资源超过大小上限';
        final notifier = h.container.read(kbProvider.notifier);
        final res = await notifier.uploadAssetBytes(
          kbId: 'kb_arch',
          fileName: 'oversize.png',
          mimeType: 'image/png',
          bytes: Uint8List.fromList(<int>[1, 2, 3, 4]),
        );

        expect(res, isNull);
        final kbState = h.container.read(kbProvider);
        expect(kbState.errorMessage, isNotNull);
        expect(kbState.errorMessage, contains('上传资源失败'));
        expect(kbState.errorMessage, contains('资源超过大小上限'));
      },
    );
  });
}

final class _SlowNoteCache implements KbLocalStore {
  final inner = InMemoryKbLocalStore();
  final started = Completer<void>(), release = Completer<void>();
  bool hold = false;
  bool holdDraft = false;
  int draftWrites = 0;
  @override
  Future<void> writeJsonString(String key, String value) async {
    if (holdDraft && key == kbPendingDraftsStorageKey) {
      draftWrites++;
      if (!started.isCompleted) {
        started.complete();
        await release.future;
      }
    }
    if (hold && key == 'kb_offline_cache_v1' && !started.isCompleted) {
      started.complete();
      await release.future;
    }
    await inner.writeJsonString(key, value);
  }

  @override
  Future<String?> readJsonString(String key) => inner.readJsonString(key);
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
