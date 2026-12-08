import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb_poc/delta_input_bridge.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/features/kb_poc/kb_poc_page.dart';
import 'package:pigcode_mobile/state/providers.dart';

import '../helpers/fake_rpc_transport.dart';

void main() {
  group('Mobile Live Preview PoC — LP-1 ~ LP-5 Widget & Performance Gates', () {
    testWidgets(
      'LP-1: single DeltaTextInputClient keeps TextInputConnection intact across Chinese IME Preedit, block split, block merge, tap switch, and vendor LCS fallback',
      (tester) async {
        KbPocDebugHandle? handle;
        const initialMd = '第一段 **重点** 文本\n第二段内容';

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: KbPocPage(
              initialMarkdown: initialMd,
              onReady: (h) => handle = h,
            ),
          ),
        );
        await tester.pump();
        expect(handle, isNotNull);

        final ctrl = handle!.controller;
        final bridge = handle!.inputBridge;
        final block0 = ctrl.blocks[0];
        final block1 = ctrl.blocks[1];

        // Focus the editor once -> opens exactly 1 TextInputConnection.
        await tester.tap(find.byKey(ValueKey<String>('kb-block-${block0.id}')));
        await tester.pump();

        expect(bridge.isAttached, isTrue);
        expect(bridge.connectionOpenCount, equals(1));
        expect(bridge.connectionCloseCount, equals(0));

        // 1. Place caret at end of block0 and simulate Chinese IME Preedit:
        //    "ni" -> "ni'hao" (active composing) -> commit "你好".
        final end0 = block0.source.length;
        ctrl.setCaret(block0.id, end0);
        await tester.pump();

        final windowBefore = bridge.currentTextEditingValue!.text;
        bridge.updateEditingValueWithDeltas(<TextEditingDelta>[
          TextEditingDeltaReplacement(
            oldText: windowBefore,
            replacementText: 'ni',
            replacedRange: TextRange.collapsed(windowBefore.length),
            selection: TextSelection.collapsed(offset: windowBefore.length + 2),
            composing: TextRange(
              start: windowBefore.length,
              end: windowBefore.length + 2,
            ),
          ),
        ]);
        await tester.pump();

        expect(ctrl.isComposing, isTrue);
        expect(ctrl.blocks[0].source, equals('第一段 **重点** 文本ni'));
        // LP-1: Pressing Enter/Esc/Up/Down/Tab during Preedit must NOT split block or open completion!
        final countBeforeEnter = ctrl.blockCount;
        await tester.sendKeyEvent(LogicalKeyboardKey.enter);
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
        await tester.sendKeyEvent(LogicalKeyboardKey.escape);
        await tester.sendKeyEvent(LogicalKeyboardKey.tab);
        await tester.pump();
        expect(ctrl.blockCount, equals(countBeforeEnter));
        expect(ctrl.completion, isNull);

        // Commit Chinese characters "你好" (composing ends).
        final windowPreedit = bridge.currentTextEditingValue!.text;
        bridge.updateEditingValueWithDeltas(<TextEditingDelta>[
          TextEditingDeltaReplacement(
            oldText: windowPreedit,
            replacementText: '你好',
            replacedRange: TextRange(
              start: windowBefore.length,
              end: windowPreedit.length,
            ),
            selection: TextSelection.collapsed(offset: windowBefore.length + 2),
            composing: TextRange.empty,
          ),
        ]);
        await tester.pump();
        expect(ctrl.isComposing, isFalse);
        expect(ctrl.blocks[0].source, equals('第一段 **重点** 文本你好'));

        // 2. Press Enter via TextEditingDeltaInsertion('\n') -> splits block 0 into 2 blocks
        //    WITHOUT closing or recreating TextInputConnection!
        final windowCommitted = bridge.currentTextEditingValue!.text;
        bridge.updateEditingValueWithDeltas(<TextEditingDelta>[
          TextEditingDeltaInsertion(
            oldText: windowCommitted,
            textInserted: '\n',
            insertionOffset: windowCommitted.length,
            selection: TextSelection.collapsed(
              offset: windowCommitted.length + 1,
            ),
            composing: TextRange.empty,
          ),
        ]);
        await tester.pump();

        expect(ctrl.blockCount, equals(3));
        expect(bridge.connectionOpenCount, equals(1));
        expect(bridge.connectionCloseCount, equals(0));
        expect(bridge.leadingSentinelLen, equals(1));

        // 3. Press Backspace at offset 0 of the newly split block (deleting leading sentinel)
        //    -> merges back into block 0 WITHOUT reconnecting TextInputConnection!
        final splitWindow = bridge.currentTextEditingValue!.text;
        expect(splitWindow.startsWith(kLeadingSentinel), isTrue);
        bridge.updateEditingValueWithDeltas(<TextEditingDelta>[
          TextEditingDeltaDeletion(
            oldText: splitWindow,
            deletedRange: const TextRange(start: 0, end: 1),
            selection: const TextSelection.collapsed(offset: 0),
            composing: TextRange.empty,
          ),
        ]);
        await tester.pump();

        expect(ctrl.blockCount, equals(2));
        expect(ctrl.blocks[0].source, equals('第一段 **重点** 文本你好'));
        expect(bridge.connectionOpenCount, equals(1));
        expect(bridge.connectionCloseCount, equals(0));

        // 4. Tap another paragraph block -> updates synced window on SAME connection!
        await tester.tap(find.byKey(ValueKey<String>('kb-block-${block1.id}')));
        await tester.pump();

        expect(ctrl.selection.focus.blockId, equals(block1.id));
        expect(bridge.connectionOpenCount, equals(1));
        expect(bridge.connectionCloseCount, equals(0));

        // 5. Simulate vendor Android IME desynced full-buffer replacement (R3 fallback).
        bridge.updateEditingValueWithDeltas(<TextEditingDelta>[
          const TextEditingDeltaReplacement(
            oldText: 'DESYNCED_VENDOR_BUFFER',
            replacementText: '第二段内容补充',
            replacedRange: TextRange(start: 0, end: 22),
            selection: TextSelection.collapsed(offset: 7),
            composing: TextRange.empty,
          ),
        ]);
        await tester.pump();
        expect(bridge.lcsFallbackCount, greaterThanOrEqualTo(1));
        expect(ctrl.blocks[1].source, equals('第二段内容补充'));
        expect(ctrl.blocks[1].source.contains(kLeadingSentinel), isFalse);
        expect(bridge.connectionOpenCount, equals(1));
        expect(bridge.connectionCloseCount, equals(0));
      },
    );

    testWidgets(
      'LP-2: syntax instant toggle, tap hit-test < 16ms, and 3-mode switcher preserves scroll anchor (< 24px drift)',
      (tester) async {
        KbPocDebugHandle? handle;
        final longMd = List<String>.generate(
          40,
          (i) => i % 5 == 0
              ? '## 第 ${i + 1} 节标题\n'
              : '第 ${i + 1} 段包含 **加粗词** 与 [[adr/架构决策|架构链接]] 示例内容。\n',
        ).join();

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: KbPocPage(
              initialMarkdown: longMd,
              onReady: (h) => handle = h,
            ),
          ),
        );
        await tester.pump();
        expect(handle, isNotNull);

        final ctrl = handle!.controller;
        final registry = handle!.layoutRegistry;

        // Verify closed-interval expand/collapse on paragraph 1 (`**加粗词**`).
        final p1 = ctrl.blocks[1];
        // Caret at 0 (outside `**加粗词**`): concealed markers exist.
        ctrl.setCaret(p1.id, 0);
        await tester.pump();
        final collapsedProj = ctrl.projectionForBlock(p1);
        expect(collapsedProj.concealed.length, greaterThanOrEqualTo(2));

        // Move caret to left boundary of `**加粗词**` -> expands immediately!
        final boldStart = p1.source.indexOf('**');
        ctrl.setCaret(p1.id, boldStart);
        await tester.pump();
        final expandedProj = ctrl.projectionForBlock(p1);
        expect(
          expandedProj.concealed.any((r) => r.start == boldStart),
          isFalse,
        );
        // Activation latency < 16ms (16000us).
        expect(ctrl.lastActivationLatencyUs, lessThan(16000));

        // Scroll down and switch LivePreview -> Source -> Reading -> LivePreview.
        handle!.scrollController.jumpTo(420);
        await tester.pump();

        final viewportFinder = find.byKey(
          const ValueKey<String>('kb-poc-scroll-view'),
        );
        final viewportBox = tester.renderObject<RenderBox>(viewportFinder);
        final beforeAnchor = registry.captureScrollAnchor(
          viewportBox,
          ctrl.document,
        );
        expect(beforeAnchor, isNotNull);

        // Switch to Source mode.
        await tester.tap(find.text('源码'));
        await tester.pump();
        await tester.pump();
        expect(ctrl.mode, equals(ViewMode.source));

        var measuredDriftPx = 0.0;
        final sourceRect = registry
            .handleFor(beforeAnchor!.blockId)
            ?.globalBlockRect();
        if (sourceRect != null) {
          final viewportTop = viewportBox.localToGlobal(Offset.zero).dy;
          measuredDriftPx =
              ((sourceRect.top - viewportTop) -
                      beforeAnchor.offsetFromViewportTop)
                  .abs();
          expect(measuredDriftPx, lessThan(24.0));
        }

        debugPrint(
          '[LP-2 METRICS] activationUs=${ctrl.lastActivationLatencyUs}, '
          'modeSwitchScrollDriftPx=${measuredDriftPx.toStringAsFixed(2)}',
        );

        // Switch to Reading mode -> closes IME connection cleanly.
        await tester.tap(find.text('阅读'));
        await tester.pump();
        await tester.pump();
        expect(ctrl.mode, equals(ViewMode.reading));
        expect(handle!.inputBridge.isAttached, isFalse);

        // Switch back to Live Preview.
        await tester.tap(find.text('实时预览'));
        await tester.pump();
        await tester.pump();
        expect(ctrl.mode, equals(ViewMode.livePreview));
      },
    );

    testWidgets(
      'LP-3: cross-block SelectionOverlay drag handles, lossless Markdown copy, and cross-block Undo/Redo',
      (tester) async {
        KbPocDebugHandle? handle;
        const md = '# 标题一\n第一段 **重要内容** 与 [[目标|别名]]\n- [ ] 待办任务一\n第四段尾部';

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: KbPocPage(
              initialMarkdown: md,
              onReady: (h) => handle = h,
            ),
          ),
        );
        await tester.pump();
        final ctrl = handle!.controller;
        final overlay = handle!.selectionOverlay;
        final registry = handle!.layoutRegistry;

        // Long-press on block 0 to initiate selection + native SelectionOverlay.
        await tester.longPress(
          find.byKey(ValueKey<String>('kb-block-${ctrl.blocks[0].id}')),
        );
        await tester.pump();
        await tester.pump();

        expect(ctrl.selection.isCollapsed, isFalse);
        expect(overlay.hasOverlay, isTrue);

        // Drag end handle across blocks 0 -> 1 -> 2 (3 heterogeneous blocks!).
        final block2Rect = registry
            .handleFor(ctrl.blocks[2].id)!
            .globalBlockRect()!;
        overlay.dragHandleTo(
          isStartHandle: false,
          globalPosition: Offset(block2Rect.right - 8, block2Rect.center.dy),
        );
        await tester.pump();
        await tester.pump();

        expect(ctrl.selection.isMultiBlock, isTrue);
        final copied = ctrl.copySelectedMarkdown();
        expect(copied, contains('**重要内容**'));
        expect(copied, contains('[[目标|别名]]'));
        expect(copied, contains('- [ ]'));

        // Delete cross-block selection -> Undo -> Redo restores 100% original bytes.
        final beforeDelete = ctrl.document.toMarkdown();
        ctrl.deleteSelection();
        await tester.pump();
        expect(ctrl.blockCount, lessThan(4));

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-poc-undo-button')),
        );
        await tester.pump();
        expect(ctrl.document.toMarkdown(), equals(beforeDelete));

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-poc-redo-button')),
        );
        await tester.pump();
        expect(ctrl.blockCount, lessThan(4));

        // Cleanly dismiss overlay and test vertical Up/Down visual X preservation + Select All.
        overlay.hide();
        await tester.pump();

        // Undo back to 4 blocks, place caret in block 0, step down across blocks
        // via ArrowDown preserving preferredVisualX.
        ctrl.undo();
        await tester.pump();
        ctrl.setCaret(ctrl.blocks[0].id, 3);
        await tester.pump();
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
        await tester.pump();
        expect(ctrl.selection.focus.blockId, equals(ctrl.blocks[1].id));
        final savedX = ctrl.preferredVisualX;
        expect(savedX, isNotNull);
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
        await tester.pump();
        expect(ctrl.selection.focus.blockId, equals(ctrl.blocks[0].id));
        expect(ctrl.preferredVisualX, equals(savedX));

        // Select All selects exact full lossless Markdown.
        ctrl.selectAll();
        await tester.pump();
        expect(ctrl.copySelectedMarkdown(), equals(md));
        overlay.hide();
        await tester.pump();
      },
    );

    testWidgets(
      'LP-4: [[ and / completion, clickable task checkboxes with Undo, Callout collapse, GFM table cell edit & source toggle, and wikilink action bar',
      (tester) async {
        KbPocDebugHandle? handle;
        const md = '''参考 [[adr/0002-native-live-preview-editor|原生预览]]

- [ ] 待办验证项

> [!warning]+ 注意事项
> 这是 Callout 内容

| 列A | 列B |
| --- | --- |
| 原值 | 值B |
''';

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: KbPocPage(
              initialMarkdown: md,
              onReady: (h) => handle = h,
            ),
          ),
        );
        await tester.pump();
        final ctrl = handle!.controller;

        // 1. Task checkbox tap mutates `[ ]` -> `[x]` and Undo reverts `[x]` -> `[ ]`.
        final taskBlock = ctrl.blocks.firstWhere((b) => b.isTaskItem);
        expect(taskBlock.source, startsWith('- [ ] '));
        await tester.tap(
          find.byKey(ValueKey<String>('kb-task-checkbox-${taskBlock.id}')),
        );
        await tester.pump();
        expect(
          ctrl.document.blockById(taskBlock.id)!.source,
          startsWith('- [x] '),
        );
        ctrl.undo();
        await tester.pump();
        expect(
          ctrl.document.blockById(taskBlock.id)!.source,
          startsWith('- [ ] '),
        );

        // 2. Callout collapse toggle.
        final calloutBlock = ctrl.blocks.firstWhere(
          (b) => b.kind == BlockKind.callout,
        );
        expect(ctrl.isCalloutCollapsed(calloutBlock.id), isFalse);
        await tester.tap(
          find.byKey(ValueKey<String>('kb-callout-toggle-${calloutBlock.id}')),
        );
        await tester.pump();
        expect(ctrl.isCalloutCollapsed(calloutBlock.id), isTrue);

        // 3. GFM table cell edit + Undo + source toggle.
        final tableBlock = ctrl.blocks.firstWhere(
          (b) => b.kind == BlockKind.table,
        );
        await tester.tap(
          find.byKey(ValueKey<String>('kb-table-cell-${tableBlock.id}-1-0')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('kb-table-cell-editor-input')),
          '新单元格值',
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-table-cell-editor-save')),
        );
        await tester.pumpAndSettle();
        expect(
          ctrl.document.blockById(tableBlock.id)!.source,
          contains('新单元格值'),
        );
        ctrl.undo();
        await tester.pump();
        expect(
          ctrl.document.blockById(tableBlock.id)!.source,
          contains('原值'),
        );

        await tester.tap(
          find.byKey(ValueKey<String>('kb-table-toggle-${tableBlock.id}')),
        );
        await tester.pump();
        expect(ctrl.isTableInSourceMode(tableBlock.id), isTrue);

        // 4. `[[` wikilink completion overlay (< 10ms filter) + auto-collapse on accept.
        final p0 = ctrl.blocks.first;
        ctrl.applyImeEdit(
          blockId: p0.id,
          startUtf16: p0.source.length,
          endUtf16: p0.source.length,
          replacement: ' [[架构',
          selectionBaseUtf16: p0.source.length + 5,
          selectionExtentUtf16: p0.source.length + 5,
          composing: TextRange.empty,
        );
        await tester.pump();

        expect(find.byKey(const ValueKey<String>('kb-completion-bar')), findsOneWidget);
        expect(ctrl.completion, isNotNull);
        expect(ctrl.completion!.filterElapsedUs, lessThan(10000));

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-completion-item-架构决策#存储层')),
        );
        await tester.pump();

        final updatedP0 = ctrl.document.blockById(p0.id)!;
        expect(updatedP0.source, contains('[[adr/架构决策#存储层|存储设计]] '));
        expect(ctrl.completion, isNull);
        // Caret sits after trailing space -> inserted wikilink auto-collapses to alias replacement!
        final projAfter = ctrl.projectionForBlock(updatedP0);
        expect(
          projAfter.replacements.any((r) => r.displayText == '存储设计'),
          isTrue,
        );

        // 5. `/` slash command trigger & accept (`/task` -> `- [ ] `).
        final blankIdx = ctrl.blocks.indexWhere((b) => b.source.isEmpty);
        final slashBlock = ctrl.blocks[blankIdx];
        ctrl.applyImeEdit(
          blockId: slashBlock.id,
          startUtf16: 0,
          endUtf16: 0,
          replacement: '/task',
          selectionBaseUtf16: 5,
          selectionExtentUtf16: 5,
          composing: TextRange.empty,
        );
        await tester.pump();
        expect(ctrl.completion, isNotNull);
        expect(ctrl.completion!.items.first.id, equals('task'));
        expect(ctrl.acceptCompletion(), isTrue);
        await tester.pump();
        expect(ctrl.document.blockById(slashBlock.id)!.source, equals('- [ ] '));

        // 6. Wikilink quick action bar ("跳转 / 编辑源码").
        ctrl.handleLinkTap(
          blockId: updatedP0.id,
          link: projAfter.links.first,
          tapOffsetUtf16: 5,
        );
        await tester.pump();
        expect(
          find.byKey(const ValueKey<String>('kb-link-action-bar')),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-link-action-jump')),
        );
        await tester.pump();
        expect(
          ctrl.lastNavigatedLink,
          equals('adr/0002-native-live-preview-editor'),
        );
        debugPrint(
          '[LP-4 METRICS] wikilinkFilterUs=${ctrl.lastCompletionFilterUs}',
        );
      },
    );

    testWidgets(
      'LP-5: 10,000-line CJK/English benchmark virtualizes SliverList, layouts fast, and keeps typing updates < 16ms',
      (tester) async {
        KbPocDebugHandle? handle;
        final totalSw = Stopwatch()..start();

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: KbPocPage(
              startInBenchMode: true,
              onReady: (h) => handle = h,
            ),
          ),
        );
        await tester.pump();
        totalSw.stop();

        expect(handle, isNotNull);
        final ctrl = handle!.controller;
        final registry = handle!.layoutRegistry;

        // Verify SliverList virtualization: only visible viewport + cacheExtent blocks mount!
        expect(ctrl.blockCount, greaterThan(3000));
        expect(registry.mountedBlockCount, lessThan(80));
        // First layout + parse in widget test environment completes briskly.
        expect(handle!.parseMs, lessThan(250.0));

        // Scroll to mid-document (~50%) and time 20 consecutive typing deltas.
        final maxScroll = handle!.scrollController.position.maxScrollExtent;
        handle!.scrollController.jumpTo(maxScroll * 0.5);
        await tester.pump();

        final midBlock = ctrl.blocks[ctrl.blockCount ~/ 2];
        ctrl.setCaret(midBlock.id, midBlock.source.length);
        await tester.pump();

        final editSamplesUs = <int>[];
        for (var i = 0; i < 20; i++) {
          final b = ctrl.document.blockById(midBlock.id)!;
          final sw = Stopwatch()..start();
          ctrl.applyImeEdit(
            blockId: b.id,
            startUtf16: b.source.length,
            endUtf16: b.source.length,
            replacement: '字',
            selectionBaseUtf16: b.source.length + 1,
            selectionExtentUtf16: b.source.length + 1,
            composing: TextRange.empty,
          );
          await tester.pump();
          sw.stop();
          editSamplesUs.add(sw.elapsedMicroseconds);
        }

        editSamplesUs.sort();
        final p99Us =
            editSamplesUs[(editSamplesUs.length * 0.99).floor().clamp(
              0,
              editSamplesUs.length - 1,
            )];
        final p50Us = editSamplesUs[editSamplesUs.length ~/ 2];
        // Core controller incremental edit latency must be well under 16ms (60Hz budget).
        expect(ctrl.lastEditLatencyUs, lessThan(16000));
        // Full widget pump p99 in headless test stays snappy.
        expect(p99Us, lessThan(50000));
        debugPrint(
          '[LP-5 METRICS] blocks=${ctrl.blockCount}, '
          'mountedBlocks=${registry.mountedBlockCount}, '
          'parseMs=${handle!.parseMs.toStringAsFixed(2)}, '
          'firstLayoutMs=${handle!.firstLayoutMs.toStringAsFixed(2)}, '
          'controllerEditUs=${ctrl.lastEditLatencyUs}, '
          'pumpEditP50Ms=${(p50Us / 1000.0).toStringAsFixed(2)}, '
          'pumpEditP99Ms=${(p99Us / 1000.0).toStringAsFixed(2)}',
        );
      },
    );

    testWidgets(
      'AppShell non-intrusive debug dev entry stays hidden by default and launches KbPocPage when enabled',
      (tester) async {
        final store = InMemorySecureStore();
        final transport = FakeRpcTransport();
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
          ],
        );
        addTearDown(container.dispose);

        // Default AppShell does NOT show dev button AND long-pressing production
        // Hosts tab does NOT open KbPocPage (zero hidden PoC trigger in production shell).
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(autoBootstrap: false, initialTab: 1),
            ),
          ),
        );
        await tester.pump();
        expect(
          find.byKey(const ValueKey<String>('dev-open-kb-poc')),
          findsNothing,
        );
        await tester.longPress(
          find.byKey(const ValueKey<String>('nav-hosts-tab')),
        );
        await tester.pumpAndSettle();
        expect(find.byType(KbPocPage), findsNothing);

        // Enabling showKbPocDevEntry reveals the dev entry and navigates to KbPocPage.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: 1,
                showKbPocDevEntry: true,
              ),
            ),
          ),
        );
        await tester.pump();
        await tester.tap(find.byKey(const ValueKey<String>('dev-open-kb-poc')));
        await tester.pumpAndSettle();
        expect(find.byType(KbPocPage), findsOneWidget);
      },
    );
  });
}
