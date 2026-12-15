import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../app/theme.dart';
import 'benchmark_generator.dart';
import 'block_layout_registry.dart';
import 'block_renderers.dart';
import 'block_sliver.dart';
import 'completion_overlay.dart';
import 'delta_input_bridge.dart';
import 'document_model.dart';
import 'editor_controller.dart';
import 'history_buttons.dart';
import 'projection.dart';
import 'selection_overlay_controller.dart';

/// Exposed handles for automated LP-1~LP-5 widget/perf testing without global state.
class KbPocDebugHandle {
  const KbPocDebugHandle({
    required this.controller,
    required this.inputBridge,
    required this.layoutRegistry,
    required this.selectionOverlay,
    required this.scrollController,
    required this.focusNode,
    required this.firstLayoutMs,
    required this.parseMs,
  });

  final KbEditorController controller;
  final KbDeltaInputBridge inputBridge;
  final BlockLayoutRegistry layoutRegistry;
  final KbSelectionOverlayController selectionOverlay;
  final ScrollController scrollController;
  final FocusNode focusNode;
  final double firstLayoutMs;
  final double parseMs;
}

/// Pure-Dart native inline Live Preview Knowledge Base editor PoC page
/// implementing Gate 0 Slice P3 (LP-1 ~ LP-6).
class KbPocPage extends StatefulWidget {
  const KbPocPage({
    super.key,
    this.controller,
    this.initialMarkdown,
    this.startInBenchMode = false,
    this.onReady,
  });

  final KbEditorController? controller;
  final String? initialMarkdown;
  final bool startInBenchMode;
  final ValueChanged<KbPocDebugHandle>? onReady;

  @override
  State<KbPocPage> createState() => _KbPocPageState();
}

class _KbPocPageState extends State<KbPocPage> {
  late final KbEditorController _controller;
  late final bool _ownsController;
  late final KbDeltaInputBridge _inputBridge;
  late final BlockLayoutRegistry _registry;
  late final KbSelectionOverlayController _selectionOverlay;
  final FocusNode _focusNode = FocusNode(debugLabel: 'kb-poc-document-focus');
  final ScrollController _scrollController = ScrollController();
  final GlobalKey _viewportKey = GlobalKey();
  final LayerLink _startHandleLink = LayerLink();
  final LayerLink _endHandleLink = LayerLink();
  final LayerLink _toolbarLink = LayerLink();

  Timer? _caretBlinkTimer;
  final _caretVisible = ValueNotifier(true);
  late KbEditorControls _controls;
  bool _isBenchMode = false;
  bool _frontmatterExpanded = false;
  KbBenchmarkStats? _benchStats;
  double _parseMs = 0;
  double _firstLayoutMs = 0;
  bool _notifiedReady = false;
  late final Stopwatch _firstFrameStopwatch;
  final _telemetry = ValueNotifier(0);
  Timer? _telemetryTimer;
  // Sample the latest input and viewport data at a readable rate. Input
  // itself, accessibility, undo and the timing counters stay synchronous.
  void _sampleTelemetry() {
    _telemetryTimer ??= Timer(const Duration(milliseconds: 250), () {
      _telemetryTimer = null;
      if (mounted) _telemetry.value++;
    });
  }

  @override
  void initState() {
    super.initState();
    _firstFrameStopwatch = Stopwatch()..start();
    _isBenchMode = widget.startInBenchMode;

    if (widget.controller != null) {
      _controller = widget.controller!;
      _ownsController = false;
    } else {
      final parseSw = Stopwatch()..start();
      String md;
      if (_isBenchMode) {
        _benchStats = KbBenchmarkGenerator.generate10kDocument();
        md = _benchStats!.markdown;
      } else {
        md = widget.initialMarkdown ?? kKbPocSampleMarkdown;
      }
      _controller = KbEditorController.fromMarkdown(md);
      parseSw.stop();
      _parseMs = parseSw.elapsedMicroseconds / 1000.0;
      _ownsController = true;
    }

    _registry = BlockLayoutRegistry();
    _inputBridge = KbDeltaInputBridge(controller: _controller);
    _selectionOverlay = KbSelectionOverlayController(
      controller: _controller,
      registry: _registry,
      scrollController: _scrollController,
      viewportKey: _viewportKey,
      startHandleLayerLink: _startHandleLink,
      endHandleLayerLink: _endHandleLink,
      toolbarLayerLink: _toolbarLink,
    );

    _controller.onSyncPlatformInput = _handleSyncPlatformInput;
    _controls = _controller.controls;
    _controller.addListener(_onControllerChanged);
    _focusNode.addListener(_onFocusChanged);
    _scrollController.addListener(_onScrollChanged);

    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) {
        return;
      }
      _firstFrameStopwatch.stop();
      _firstLayoutMs = _firstFrameStopwatch.elapsedMicroseconds / 1000.0;
      if (!_notifiedReady) {
        _notifiedReady = true;
        widget.onReady?.call(
          KbPocDebugHandle(
            controller: _controller,
            inputBridge: _inputBridge,
            layoutRegistry: _registry,
            selectionOverlay: _selectionOverlay,
            scrollController: _scrollController,
            focusNode: _focusNode,
            firstLayoutMs: _firstLayoutMs,
            parseMs: _parseMs,
          ),
        );
      }
      if (_isBenchMode) {
        setState(() {});
      }
    });
  }

  @override
  void dispose() {
    _telemetryTimer?.cancel();
    _telemetry.dispose();
    _caretVisible.dispose();
    _caretBlinkTimer?.cancel();
    _scrollController.removeListener(_onScrollChanged);
    _focusNode.removeListener(_onFocusChanged);
    _controller.removeListener(_onControllerChanged);
    if (identical(_controller.onSyncPlatformInput, _handleSyncPlatformInput)) {
      _controller.onSyncPlatformInput = null;
    }
    _inputBridge.closeConnection();
    _selectionOverlay.dispose();
    _focusNode.dispose();
    _scrollController.dispose();
    if (_ownsController) {
      _controller.dispose();
    }
    super.dispose();
  }

  void _handleSyncPlatformInput() {
    if (_focusNode.hasFocus && _controller.mode != ViewMode.reading) {
      _inputBridge.openOrSyncConnection();
    } else if (_controller.mode == ViewMode.reading) {
      _inputBridge.closeConnection();
    }
  }

  void _onFocusChanged() {
    if (_focusNode.hasFocus && _controller.mode != ViewMode.reading) {
      _inputBridge.openOrSyncConnection();
      _startCaretBlink();
    } else {
      _stopCaretBlink();
      _inputBridge.closeConnection();
      _selectionOverlay.hide();
    }
    if (mounted) {
      setState(() {});
    }
  }

  void _onControllerChanged() {
    if (!mounted) {
      return;
    }
    _resetCaretBlink();
    _sampleTelemetry();
    final next = _controller.controls;
    final changed = _controls != next;
    _controls = next;
    if (!changed && _controller.selection.isCollapsed) return;
    setState(() {});
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) {
        return;
      }
      if (!_controller.selection.isCollapsed) {
        _selectionOverlay.syncOverlay(context, showToolbar: true);
        setState(() {});
      } else {
        _selectionOverlay.hide();
      }
    });
  }

  void _onScrollChanged() {
    _sampleTelemetry();
    if (!_controller.selection.isCollapsed && mounted) {
      _selectionOverlay.syncOverlay(context, showToolbar: false);
      setState(() {});
    }
  }

  void _startCaretBlink() {
    _caretVisible.value = true;
    _caretBlinkTimer?.cancel();
    _caretBlinkTimer = Timer.periodic(const Duration(milliseconds: 540), (_) {
      if (!mounted || !_focusNode.hasFocus) {
        return;
      }
      _caretVisible.value = !_caretVisible.value;
    });
  }

  void _resetCaretBlink() {
    if (!_focusNode.hasFocus) {
      return;
    }
    _caretVisible.value = true;
    _startCaretBlink();
  }

  void _stopCaretBlink() {
    _caretBlinkTimer?.cancel();
    _caretBlinkTimer = null;
    _caretVisible.value = false;
  }

  void _activateEditorFocus() {
    if (_controller.mode == ViewMode.reading) {
      return;
    }
    if (!_focusNode.hasFocus) {
      _focusNode.requestFocus();
    }
    _inputBridge.openOrSyncConnection();
  }

  void _handleBlockTap(BlockNode block, DocPos pos, ProjectedLink? hitLink) {
    if (hitLink != null && _controller.mode != ViewMode.source) {
      // Check if caret was not already inside this link -> offer Jump / Edit.
      final activeSel = _controller.document.selectionRangeInBlock(block.id);
      final alreadyEditingLink =
          activeSel != null &&
          hitLink.range.intersectsClosed(activeSel.start, activeSel.end);
      if (!alreadyEditingLink) {
        _controller.handleLinkTap(
          blockId: block.id,
          link: hitLink,
          tapOffsetUtf16: pos.utf16Offset,
        );
        return;
      }
    }
    _controller.setCaret(pos.blockId, pos.utf16Offset);
    _activateEditorFocus();
  }

  void _handleBlockLongPress(BlockNode block, DocPos pos) {
    // Select the word/segment around the long-pressed position and open native
    // cross-block SelectionOverlay handles + toolbar (LP-3).
    final src = block.source;
    if (src.isEmpty) {
      _controller.setCaret(pos.blockId, 0);
      return;
    }
    var start = pos.utf16Offset.clamp(0, src.length);
    var end = start;
    while (start > 0 && !_isWordBreak(src.codeUnitAt(start - 1))) {
      start -= 1;
    }
    while (end < src.length && !_isWordBreak(src.codeUnitAt(end))) {
      end += 1;
    }
    if (start == end) {
      start = (pos.utf16Offset - 1).clamp(0, src.length);
      end = (pos.utf16Offset + 1).clamp(start, src.length);
    }
    _controller.setSelection(
      DocSelection(
        anchor: DocPos(blockId: block.id, utf16Offset: start),
        focus: DocPos(blockId: block.id, utf16Offset: end),
      ),
    );
    _activateEditorFocus();
  }

  bool _isWordBreak(int cu) =>
      cu == 0x20 || cu == 0x0A || cu == 0x09 || cu == 0x3002 || cu == 0xFF0C;

  Future<void> _handleEditTableCell(
    BlockNode block,
    int row,
    int col,
    String currentValue,
  ) async {
    final saved = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      builder: (_) =>
          _TableCellEditSheet(row: row, col: col, initialValue: currentValue),
    );
    if (saved != null && mounted) {
      _controller.updateTableCell(block.id, row, col, saved);
    }
  }

  /// Switches LivePreview / Source / Reading while preserving the topmost
  /// visible block's vertical viewport anchor (`< 24px` drift — LP-2).
  void _switchModePreservingAnchor(ViewMode nextMode) {
    if (_controller.mode == nextMode) {
      return;
    }
    final viewportBox =
        _viewportKey.currentContext?.findRenderObject() as RenderBox?;
    final anchor = viewportBox != null
        ? _registry.captureScrollAnchor(viewportBox, _controller.document)
        : null;

    _controller.setMode(nextMode);

    if (anchor != null && _scrollController.hasClients) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || !_scrollController.hasClients) {
          return;
        }
        final box =
            _viewportKey.currentContext?.findRenderObject() as RenderBox?;
        final handle = _registry.handleFor(anchor.blockId);
        final rect = handle?.globalBlockRect();
        if (box == null || rect == null) {
          return;
        }
        final viewportTop = box.localToGlobal(Offset.zero).dy;
        final currentOffset = rect.top - viewportTop;
        final delta = currentOffset - anchor.offsetFromViewportTop;
        if (delta.abs() > 1.0) {
          final target = (_scrollController.offset + delta).clamp(
            _scrollController.position.minScrollExtent,
            _scrollController.position.maxScrollExtent,
          );
          _scrollController.jumpTo(target);
        }
      });
    }
  }

  void _toggleBenchMode() {
    final parseSw = Stopwatch()..start();
    final nextBench = !_isBenchMode;
    String nextMarkdown;
    if (nextBench) {
      _benchStats ??= KbBenchmarkGenerator.generate10kDocument();
      nextMarkdown = _benchStats!.markdown;
    } else {
      nextMarkdown = widget.initialMarkdown ?? kKbPocSampleMarkdown;
    }
    _controller.loadMarkdown(nextMarkdown);
    parseSw.stop();
    setState(() {
      _isBenchMode = nextBench;
      _parseMs = parseSw.elapsedMicroseconds / 1000.0;
    });
    if (_scrollController.hasClients) {
      _scrollController.jumpTo(0);
    }
  }

  KeyEventResult _handleKeyEvent(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    // LP-1: Shield Enter/Esc/Up/Down/Tab during Chinese IME Preedit so neither
    // the editor nor FocusTraversalGroup intercepts them (never splits blocks or
    // steals focus mid-composition).
    final key = event.logicalKey;
    if (_controller.isComposing) {
      if (key == LogicalKeyboardKey.enter ||
          key == LogicalKeyboardKey.escape ||
          key == LogicalKeyboardKey.arrowUp ||
          key == LogicalKeyboardKey.arrowDown ||
          key == LogicalKeyboardKey.tab) {
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }

    final primaryModifier =
        HardwareKeyboard.instance.isMetaPressed ||
        HardwareKeyboard.instance.isControlPressed;
    final shift = HardwareKeyboard.instance.isShiftPressed;

    if (primaryModifier) {
      if (key == LogicalKeyboardKey.keyZ) {
        if (shift) {
          _controller.redo();
        } else {
          _controller.undo();
        }
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyA) {
        _controller.selectAll();
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyC) {
        final md = _controller.copySelectedMarkdown();
        if (md.isNotEmpty) {
          unawaited(Clipboard.setData(ClipboardData(text: md)));
        }
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyX) {
        final md = _controller.cutSelectedMarkdown();
        if (md.isNotEmpty) {
          unawaited(Clipboard.setData(ClipboardData(text: md)));
        }
        return KeyEventResult.handled;
      }
    }

    if (key == LogicalKeyboardKey.escape) {
      if (_controller.completion != null) {
        _controller.dismissCompletion();
        return KeyEventResult.handled;
      }
      if (_controller.linkPrompt != null) {
        _controller.dismissLinkPrompt();
        return KeyEventResult.handled;
      }
      if (!_controller.selection.isCollapsed) {
        _controller.setSelection(
          DocSelection.collapsed(_controller.selection.focus),
        );
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }

    if (key == LogicalKeyboardKey.enter) {
      if (_controller.completion != null &&
          _controller.completion!.items.isNotEmpty) {
        _controller.acceptCompletion();
      } else {
        _controller.splitBlockAtCaret();
      }
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.backspace) {
      _controller.backspace();
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.arrowUp) {
      if (_controller.completion != null) {
        _controller.moveCompletionSelection(-1);
        return KeyEventResult.handled;
      }
      final moved = _registry.moveVertically(
        current: _controller.selection.focus,
        direction: -1,
        preferredVisualX: _controller.preferredVisualX,
        doc: _controller.document,
      );
      if (moved != null) {
        _controller.setPreferredVisualX(moved.visualX);
        _controller.setSelection(
          shift
              ? DocSelection(
                  anchor: _controller.selection.anchor,
                  focus: moved.pos,
                )
              : DocSelection.collapsed(moved.pos),
          resetPreferredVisualX: false,
        );
      }
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.arrowDown) {
      if (_controller.completion != null) {
        _controller.moveCompletionSelection(1);
        return KeyEventResult.handled;
      }
      final moved = _registry.moveVertically(
        current: _controller.selection.focus,
        direction: 1,
        preferredVisualX: _controller.preferredVisualX,
        doc: _controller.document,
      );
      if (moved != null) {
        _controller.setPreferredVisualX(moved.visualX);
        _controller.setSelection(
          shift
              ? DocSelection(
                  anchor: _controller.selection.anchor,
                  focus: moved.pos,
                )
              : DocSelection.collapsed(moved.pos),
          resetPreferredVisualX: false,
        );
      }
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.arrowLeft) {
      _controller.moveHorizontal(-1, extendSelection: shift);
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.arrowRight) {
      _controller.moveHorizontal(1, extendSelection: shift);
      return KeyEventResult.handled;
    }

    if (key == LogicalKeyboardKey.tab && _controller.completion != null) {
      _controller.acceptCompletion();
      return KeyEventResult.handled;
    }

    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final doc = _controller.document;
    final fmFields = doc.frontmatterFields;
    final completion = _controller.completion;
    final linkPrompt = _controller.linkPrompt;

    return Scaffold(
      backgroundColor: colors.canvas,
      appBar: AppBar(
        title: Text(_isBenchMode ? '知识库 PoC · 10k 压测' : '知识库实时预览 PoC'),
        actions: <Widget>[
          KbHistoryButtons(
            controller: _controller,
            undoKey: const ValueKey('kb-poc-undo-button'),
            redoKey: const ValueKey('kb-poc-redo-button'),
          ),
          TextButton(
            key: const ValueKey<String>('kb-poc-bench-toggle'),
            onPressed: _toggleBenchMode,
            child: Text(_isBenchMode ? '示例' : '10k 压测'),
          ),
        ],
      ),
      body: Focus(
        focusNode: _focusNode,
        onKeyEvent: _handleKeyEvent,
        child: Column(
          children: <Widget>[
            // Top 3-mode switcher (LivePreview / Source / Reading) preserving scroll anchor.
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 10, 16, 8),
              child: PigcodeInlineChoiceBar<ViewMode>(
                key: const ValueKey<String>('kb-poc-mode-switcher'),
                selected: _controller.mode,
                onChanged: _switchModePreservingAnchor,
                options:
                    const <({ViewMode value, String label, IconData? icon})>[
                      (
                        value: ViewMode.livePreview,
                        label: '实时预览',
                        icon: Icons.auto_awesome_outlined,
                      ),
                      (
                        value: ViewMode.source,
                        label: '源码',
                        icon: Icons.code_rounded,
                      ),
                      (
                        value: ViewMode.reading,
                        label: '阅读',
                        icon: Icons.menu_book_outlined,
                      ),
                    ],
              ),
            ),
            // Compact Gate 0 telemetry strip (helpful in bench & debug verification).
            ListenableBuilder(
              listenable: _telemetry,
              builder: (_, _) => _TelemetryStrip(
                colors: colors,
                blockCount: doc.blockCount,
                mountedCount: _registry.mountedBlockCount,
                connOpens: _inputBridge.connectionOpenCount,
                connCloses: _inputBridge.connectionCloseCount,
                parseMs: _parseMs,
                editMs: _controller.lastEditLatencyUs / 1000.0,
                isBenchMode: _isBenchMode,
                benchStats: _benchStats,
                lastNavigatedLink: _controller.lastNavigatedLink,
              ),
            ),
            const PigcodeHairline(),
            Expanded(
              child: Stack(
                key: _viewportKey,
                children: <Widget>[
                  CustomScrollView(
                    key: const ValueKey<String>('kb-poc-scroll-view'),
                    controller: _scrollController,
                    slivers: <Widget>[
                      if (fmFields.isNotEmpty)
                        SliverToBoxAdapter(
                          child: _FrontmatterHeader(
                            colors: colors,
                            fields: fmFields,
                            expanded: _frontmatterExpanded,
                            onToggle: () => setState(() {
                              _frontmatterExpanded = !_frontmatterExpanded;
                            }),
                          ),
                        ),
                      SliverPadding(
                        padding: const EdgeInsets.fromLTRB(16, 12, 16, 96),
                        sliver: KbBlockSliver(
                          controller: _controller,
                          caretVisible: _caretVisible,
                          builder: (context, block, visible) {
                            return KbBlockItemWidget(
                              block: block,
                              controller: _controller,
                              registry: _registry,
                              isEditorFocused: _focusNode.hasFocus,
                              caretVisible: visible,
                              onTapPosition: _handleBlockTap,
                              onLongPressPosition: _handleBlockLongPress,
                              onEditTableCell: _handleEditTableCell,
                            );
                          },
                        ),
                      ),
                    ],
                  ),
                  // LayerLink anchors driving Flutter's native SelectionOverlay
                  // teardrop handles and Copy/Cut/Paste/Select All toolbar.
                  Positioned(
                    left: _selectionOverlay.startHandleLocalOffset.dx,
                    top: _selectionOverlay.startHandleLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _startHandleLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                  Positioned(
                    left: _selectionOverlay.endHandleLocalOffset.dx,
                    top: _selectionOverlay.endHandleLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _endHandleLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                  Positioned(
                    left: _selectionOverlay.toolbarLocalOffset.dx,
                    top: _selectionOverlay.toolbarLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _toolbarLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                ],
              ),
            ),
            if (completion != null && !_controller.isComposing)
              KbCompletionBar(
                session: completion,
                onSelect: _controller.acceptCompletion,
                onDismiss: _controller.dismissCompletion,
              )
            else if (linkPrompt != null)
              KbLinkActionBar(
                prompt: linkPrompt,
                onJump: () => _controller.navigateToLink(linkPrompt.link),
                onEdit: () {
                  _controller.editPromptedLink();
                  _activateEditorFocus();
                },
                onDismiss: _controller.dismissLinkPrompt,
              ),
          ],
        ),
      ),
    );
  }
}

class _TelemetryStrip extends StatelessWidget {
  const _TelemetryStrip({
    required this.colors,
    required this.blockCount,
    required this.mountedCount,
    required this.connOpens,
    required this.connCloses,
    required this.parseMs,
    required this.editMs,
    required this.isBenchMode,
    required this.benchStats,
    required this.lastNavigatedLink,
  });

  final PigcodeColors colors;
  final int blockCount;
  final int mountedCount;
  final int connOpens;
  final int connCloses;
  final double parseMs;
  final double editMs;
  final bool isBenchMode;
  final KbBenchmarkStats? benchStats;
  final String? lastNavigatedLink;

  @override
  Widget build(BuildContext context) {
    final parts = <String>[
      if (isBenchMode && benchStats != null) '${benchStats!.lineCount} 行',
      '$blockCount 块 · 挂载 $mountedCount',
      'IME 连接 open:$connOpens close:$connCloses',
      if (parseMs > 0) '解析 ${parseMs.toStringAsFixed(1)}ms',
      if (editMs > 0) '编辑 ${editMs.toStringAsFixed(2)}ms',
      if (lastNavigatedLink != null) '已跳转: $lastNavigatedLink',
    ];
    return Container(
      key: const ValueKey<String>('kb-poc-telemetry-strip'),
      width: double.infinity,
      color: colors.field,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 5),
      child: Text(
        parts.join(' · '),
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: TextStyle(
          fontSize: 11,
          fontFamily: kIsWeb ? null : 'monospace',
          color: colors.textMuted,
        ),
      ),
    );
  }
}

class _TableCellEditSheet extends StatefulWidget {
  const _TableCellEditSheet({
    required this.row,
    required this.col,
    required this.initialValue,
  });

  final int row;
  final int col;
  final String initialValue;

  @override
  State<_TableCellEditSheet> createState() => _TableCellEditSheetState();
}

class _TableCellEditSheetState extends State<_TableCellEditSheet> {
  late final TextEditingController _textController;

  @override
  void initState() {
    super.initState();
    _textController = TextEditingController(text: widget.initialValue);
  }

  @override
  void dispose() {
    _textController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: EdgeInsets.fromLTRB(
        16,
        16,
        16,
        MediaQuery.of(context).viewInsets.bottom + 16,
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            '编辑单元格 (${widget.row + 1}, ${widget.col + 1})',
            style: TextStyle(
              fontSize: 14.5,
              fontWeight: FontWeight.w600,
              color: c.textPrimary,
            ),
          ),
          const SizedBox(height: 10),
          TextField(
            key: const ValueKey<String>('kb-table-cell-editor-input'),
            controller: _textController,
            autofocus: true,
            decoration: const InputDecoration(hintText: '输入单元格内容'),
            onSubmitted: (v) => Navigator.of(context).pop(v),
          ),
          const SizedBox(height: 12),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: <Widget>[
              TextButton(
                onPressed: () => Navigator.of(context).pop(),
                child: const Text('取消'),
              ),
              const SizedBox(width: 8),
              FilledButton(
                key: const ValueKey<String>('kb-table-cell-editor-save'),
                onPressed: () =>
                    Navigator.of(context).pop(_textController.text),
                child: const Text('保存'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _FrontmatterHeader extends StatelessWidget {
  const _FrontmatterHeader({
    required this.colors,
    required this.fields,
    required this.expanded,
    required this.onToggle,
  });

  final PigcodeColors colors;
  final Map<String, String> fields;
  final bool expanded;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    return Container(
      key: const ValueKey<String>('kb-poc-frontmatter'),
      margin: const EdgeInsets.fromLTRB(16, 12, 16, 4),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      decoration: BoxDecoration(
        color: colors.field,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: onToggle,
            child: Row(
              children: <Widget>[
                Icon(Icons.tune_rounded, size: 14, color: colors.textMuted),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    '属性 (${fields.length}) · YAML Frontmatter 隔离区',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: FontWeight.w500,
                      color: colors.textSecondary,
                    ),
                  ),
                ),
                Icon(
                  expanded
                      ? Icons.expand_less_rounded
                      : Icons.expand_more_rounded,
                  size: 16,
                  color: colors.textMuted,
                ),
              ],
            ),
          ),
          if (expanded) ...<Widget>[
            const SizedBox(height: 8),
            const PigcodeHairline(),
            const SizedBox(height: 6),
            for (final entry in fields.entries)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 2),
                child: Row(
                  children: <Widget>[
                    SizedBox(
                      width: 86,
                      child: Text(
                        entry.key,
                        style: TextStyle(
                          fontSize: 11.5,
                          color: colors.textMuted,
                        ),
                      ),
                    ),
                    Expanded(
                      child: Text(
                        entry.value,
                        style: TextStyle(
                          fontSize: 12,
                          color: colors.textPrimary,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
          ],
        ],
      ),
    );
  }
}
