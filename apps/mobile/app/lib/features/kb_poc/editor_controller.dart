import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'document_model.dart';
import 'projection.dart';
import 'utf_offset.dart';

/// Trigger kind for inline completion overlays (`[[` wikilinks or `/` slash commands).
enum CompletionKind { wikilink, slash }

/// Candidate item displayed in the completion overlay bar (LP-4).
@immutable
class CompletionItem {
  const CompletionItem({
    required this.id,
    required this.label,
    required this.subtitle,
    required this.insertText,
    this.isSlash = false,
  });

  final String id;
  final String label;
  final String subtitle;
  final String insertText;
  final bool isSlash;
}

/// Active completion popup session state.
@immutable
class CompletionSession {
  const CompletionSession({
    required this.kind,
    required this.blockId,
    required this.triggerStartUtf16,
    required this.queryEndUtf16,
    required this.query,
    required this.items,
    required this.selectedIndex,
    required this.filterElapsedUs,
  });

  final CompletionKind kind;
  final int blockId;
  final int triggerStartUtf16;
  final int queryEndUtf16;
  final String query;
  final List<CompletionItem> items;
  final int selectedIndex;
  final int filterElapsedUs;

  CompletionSession copyWith({int? selectedIndex}) {
    return CompletionSession(
      kind: kind,
      blockId: blockId,
      triggerStartUtf16: triggerStartUtf16,
      queryEndUtf16: queryEndUtf16,
      query: query,
      items: items,
      selectedIndex: selectedIndex ?? this.selectedIndex,
      filterElapsedUs: filterElapsedUs,
    );
  }
}

/// Transient action bar shown when tapping a wikilink / link in Live Preview (LP-4).
@immutable
class LinkActionPrompt {
  const LinkActionPrompt({
    required this.blockId,
    required this.link,
    required this.tapOffsetUtf16,
  });

  final int blockId;
  final ProjectedLink link;
  final int tapOffsetUtf16;
}

/// Central document + interaction state coordinator for the Mobile pure-Dart
/// Live Preview PoC.
class KbEditorController extends ChangeNotifier {
  KbEditorController({
    required this._document,
    ViewMode initialMode = ViewMode.livePreview,
    List<CompletionItem>? wikilinkCatalog,
  }) : _mode = initialMode,
       _wikilinkCatalog = wikilinkCatalog ?? defaultWikilinkCatalog {
    _initDefaultCalloutCollapseStates();
  }

  factory KbEditorController.fromMarkdown(
    String markdown, {
    ViewMode initialMode = ViewMode.livePreview,
    List<CompletionItem>? wikilinkCatalog,
  }) {
    return KbEditorController(
      document: DocumentBuffer.fromMarkdown(markdown),
      initialMode: initialMode,
      wikilinkCatalog: wikilinkCatalog,
    );
  }

  static const List<CompletionItem> defaultWikilinkCatalog = <CompletionItem>[
    CompletionItem(
      id: 'adr/0002-native-live-preview-editor',
      label: 'ADR-0002 原生行内实时预览',
      subtitle: 'adr/0002-native-live-preview-editor',
      insertText: '[[adr/0002-native-live-preview-editor|原生行内实时预览]] ',
    ),
    CompletionItem(
      id: 'adr/0003-pigcode-native-structured-kb-format',
      label: 'ADR-0003 自有结构化知识库格式',
      subtitle: 'adr/0003-pigcode-native-structured-kb-format',
      insertText: '[[adr/0003-pigcode-native-structured-kb-format|自有结构化格式]] ',
    ),
    CompletionItem(
      id: 'adr/0004-kb-storage-and-cross-platform-boundary',
      label: 'ADR-0004 知识库内核与双端边界',
      subtitle: 'adr/0004-kb-storage-and-cross-platform-boundary',
      insertText:
          '[[adr/0004-kb-storage-and-cross-platform-boundary|存储与双端边界]] ',
    ),
    CompletionItem(
      id: 'research/live-preview-poc-gate',
      label: 'KB Gate 0 门禁设计',
      subtitle: 'research/live-preview-poc-gate',
      insertText: '[[research/live-preview-poc-gate|KB Gate 0 门禁]] ',
    ),
    CompletionItem(
      id: '架构决策#存储层',
      label: '架构决策 · 存储层',
      subtitle: 'adr/架构决策#存储层',
      insertText: '[[adr/架构决策#存储层|存储设计]] ',
    ),
    CompletionItem(
      id: '性能基线报告',
      label: '万行性能基线报告',
      subtitle: 'bench/性能基线报告',
      insertText: '[[bench/性能基线报告|性能基线]] ',
    ),
    CompletionItem(
      id: '移动伴侣编辑器',
      label: '移动伴侣纯 Dart 编辑器',
      subtitle: 'mobile/移动伴侣编辑器',
      insertText: '[[mobile/移动伴侣编辑器|纯 Dart 编辑器]] ',
    ),
  ];

  static const List<CompletionItem> defaultSlashCommands = <CompletionItem>[
    CompletionItem(
      id: 'h1',
      label: '一级标题',
      subtitle: '# 标题',
      insertText: '# ',
      isSlash: true,
    ),
    CompletionItem(
      id: 'h2',
      label: '二级标题',
      subtitle: '## 标题',
      insertText: '## ',
      isSlash: true,
    ),
    CompletionItem(
      id: 'task',
      label: '任务待办',
      subtitle: '- [ ] 待办事项',
      insertText: '- [ ] ',
      isSlash: true,
    ),
    CompletionItem(
      id: 'callout',
      label: 'Callout 提示块',
      subtitle: '> [!note]+ 提示',
      insertText: '> [!note]+ 提示\n> ',
      isSlash: true,
    ),
    CompletionItem(
      id: 'code',
      label: '代码块',
      subtitle: '```dart ... ```',
      insertText: '```dart\n// code\n```',
      isSlash: true,
    ),
    CompletionItem(
      id: 'table',
      label: 'GFM 表格',
      subtitle: '| 列 1 | 列 2 |',
      insertText: '| 字段 | 说明 |\n| --- | --- |\n| 示例 | 内容 |',
      isSlash: true,
    ),
    CompletionItem(
      id: 'math',
      label: '数学公式块',
      subtitle: r'$$ E = mc^2 $$',
      insertText: '\$\$\nE = mc^2\n\$\$',
      isSlash: true,
    ),
    CompletionItem(
      id: 'mermaid',
      label: 'Mermaid 图表',
      subtitle: '```mermaid',
      insertText: '```mermaid\nflowchart LR\n  A --> B\n```',
      isSlash: true,
    ),
    CompletionItem(
      id: 'template',
      label: '套用模板',
      subtitle: '从知识库模板插入内容',
      insertText: '',
      isSlash: true,
    ),
  ];

  DocumentBuffer _document;
  ViewMode _mode;
  List<CompletionItem> _wikilinkCatalog;

  /// Active IME composing range in UTF-16 offsets of [composingBlockId].
  int? _composingBlockId;
  TextRange _composingRange = TextRange.empty;

  /// Frozen conceal/replacement selection anchor while IME composing is active
  /// on a block, preventing mid-Preedit conceal churn (LP-1 / R1).
  SourceRange? _frozenProjectionSelection;

  /// Per-block UI states for collapsible callouts and table raw-source toggle.
  final Map<int, bool> _calloutCollapsed = <int, bool>{};
  final Set<int> _tableSourceExpanded = <int>{};

  /// Active `[[` or `/` completion session.
  CompletionSession? _completion;

  /// Active link quick-action bar (LP-4).
  LinkActionPrompt? _linkPrompt;

  /// Last navigated wikilink target (for telemetry / UI toast / tests).
  String? _lastNavigatedLink;

  /// Stored visual X coordinate for cross-block Up/Down navigation (LP-3).
  double? _preferredVisualX;

  /// Telemetry for LP-2 / LP-4 / LP-5 verification.
  int lastActivationLatencyUs = 0;
  int lastEditLatencyUs = 0;
  int lastCompletionFilterUs = 0;

  /// Optional callback invoked when the controller mutates the document or
  /// selection programmatically so the single [DeltaTextInputClient] bridge can
  /// call `setEditingState` without ever tearing down the connection.
  VoidCallback? onSyncPlatformInput;

  /// Optional callback invoked whenever the user edits the document content
  /// (never invoked on programmatic [loadMarkdown]), supplying full lossless Markdown.
  ValueChanged<MarkdownSnapshot>? onDocumentEdited;

  /// Optional callback invoked when the user jumps to a wikilink target.
  ValueChanged<ProjectedLink>? onNavigateLink;

  /// Updates the live `[[` wikilink autocomplete candidate catalog dynamically.
  void setWikilinkCatalog(List<CompletionItem> items) {
    _wikilinkCatalog = List<CompletionItem>.unmodifiable(items);
    if (_completion?.kind == CompletionKind.wikilink) {
      _refreshCompletion();
      notifyListeners();
    }
  }

  /// Moves caret to the start of block [blockIndex] (used by Outline jump).
  void jumpToBlockIndex(int blockIndex) {
    if (_document.blockCount == 0) {
      return;
    }
    final clamped = blockIndex.clamp(0, _document.blockCount - 1);
    final block = _document.blockAt(clamped);
    setCaret(block.id, 0);
  }

  DocumentBuffer get document => _document;
  ViewMode get mode => _mode;
  DocSelection get selection => _document.selection;
  List<BlockNode> get blocks => _document.blocks;
  int get blockCount => _document.blockCount;

  bool get isComposing =>
      _composingBlockId != null &&
      _composingRange.isValid &&
      !_composingRange.isCollapsed;

  int? get composingBlockId => _composingBlockId;
  TextRange get composingRange => _composingRange;

  CompletionSession? get completion => _completion;
  LinkActionPrompt? get linkPrompt => _linkPrompt;
  String? get lastNavigatedLink => _lastNavigatedLink;
  double? get preferredVisualX => _preferredVisualX;

  bool get canUndo => _document.canUndo;
  bool get canRedo => _document.canRedo;

  /// Undo/redo availability is independent from the document layout.
  late final _history = ValueNotifier((canUndo, canRedo));
  ValueListenable<(bool, bool)> get history => _history;

  @override
  void notifyListeners() {
    _history.value = (canUndo, canRedo);
    super.notifyListeners();
  }

  @override
  void dispose() {
    _history.dispose();
    super.dispose();
  }

  /// Returns the effective composing range for [blockId], or `null` if none.
  TextRange? composingRangeForBlock(int blockId) {
    if (_composingBlockId != blockId ||
        !_composingRange.isValid ||
        _composingRange.isCollapsed) {
      return null;
    }
    final block = _document.blockById(blockId);
    if (block == null) {
      return null;
    }
    final s = _composingRange.start.clamp(0, block.source.length);
    final e = _composingRange.end.clamp(s, block.source.length);
    if (e <= s) {
      return null;
    }
    return TextRange(start: s, end: e);
  }

  /// Computes [BlockProjection] for [block], respecting Preedit freeze during
  /// active Chinese IME composition (LP-1).
  BlockProjection projectionForBlock(BlockNode block) {
    SourceRange? activeSel = _document.selectionRangeInBlock(block.id);
    if (isComposing &&
        _composingBlockId == block.id &&
        _frozenProjectionSelection != null) {
      final len = block.source.length;
      final fs = _frozenProjectionSelection!.start.clamp(0, len);
      final fe = _frozenProjectionSelection!.end.clamp(fs, len);
      activeSel = SourceRange(fs, fe);
    }
    return projectBlock(block, activeSel, _mode);
  }

  bool isCalloutCollapsed(int blockId) => _calloutCollapsed[blockId] ?? false;

  bool isTableInSourceMode(int blockId) =>
      _mode == ViewMode.source || _tableSourceExpanded.contains(blockId);

  /// Replaces the entire loaded document (e.g. switching between sample note
  /// and 10,000-line benchmark document).
  void loadMarkdown(String markdown) =>
      loadDocument(DocumentBuffer.fromMarkdown(markdown));

  /// 恢复笔记自己的选区与撤销历史。输入法组合态和浮层只属于当前编辑器。
  void loadDocument(DocumentBuffer document) {
    _clearComposingState();
    _document = document;
    _completion = null;
    _linkPrompt = null;
    _calloutCollapsed.clear();
    _tableSourceExpanded.clear();
    _preferredVisualX = null;
    _initDefaultCalloutCollapseStates();
    notifyListeners();
    onSyncPlatformInput?.call();
  }

  /// Switches between `LivePreview`, `Source`, and `Reading` modes (LP-2).
  void setMode(ViewMode nextMode) {
    if (_mode == nextMode) {
      return;
    }
    _mode = nextMode;
    if (nextMode == ViewMode.reading) {
      _clearComposingState();
      _completion = null;
      _linkPrompt = null;
    }
    notifyListeners();
    onSyncPlatformInput?.call();
  }

  /// Updates document selection (e.g. from tapping an inactive block or dragging
  /// native selection handles) and records activation timing.
  void setSelection(
    DocSelection next, {
    bool resetPreferredVisualX = true,
    bool syncPlatform = true,
    bool clearLinkPrompt = true,
  }) {
    final sw = Stopwatch()..start();
    if (_composingBlockId != null && _composingBlockId != next.focus.blockId) {
      _clearComposingState();
    }
    _document.setSelection(next);
    if (resetPreferredVisualX) {
      _preferredVisualX = null;
    }
    if (clearLinkPrompt) {
      _linkPrompt = null;
    }
    _refreshCompletion();
    sw.stop();
    lastActivationLatencyUs = sw.elapsedMicroseconds;
    notifyListeners();
    if (syncPlatform) {
      onSyncPlatformInput?.call();
    }
  }

  /// Convenience helper for setting a collapsed caret at `(blockId, utf16Offset)`.
  void setCaret(
    int blockId,
    int utf16Offset, {
    bool resetPreferredVisualX = true,
    bool syncPlatform = true,
  }) {
    setSelection(
      DocSelection.collapsed(
        DocPos(blockId: blockId, utf16Offset: utf16Offset),
      ),
      resetPreferredVisualX: resetPreferredVisualX,
      syncPlatform: syncPlatform,
    );
  }

  void setPreferredVisualX(double? x) {
    _preferredVisualX = x;
  }

  /// Selects the entire document (`⌘A` / toolbar Select All).
  void selectAll() {
    _clearComposingState();
    _completion = null;
    _linkPrompt = null;
    _document.selectAll();
    notifyListeners();
    onSyncPlatformInput?.call();
  }

  /// Applies an edit delivered by [KbDeltaInputBridge] (including Chinese IME
  /// Preedit updates and commits) without recreating `TextInputConnection`.
  void applyImeEdit({
    required int blockId,
    required int startUtf16,
    required int endUtf16,
    required String replacement,
    required int selectionBaseUtf16,
    required int selectionExtentUtf16,
    required TextRange composing,
    bool syncPlatform = false,
  }) {
    if (_mode == ViewMode.reading) {
      return;
    }
    final sw = Stopwatch()..start();
    final blockBefore = _document.blockById(blockId);
    if (blockBefore == null) {
      return;
    }

    if (isComposing && _composingBlockId != blockId) _clearComposingState();
    final wasComposing = isComposing && _composingBlockId == blockId;
    final nowComposing = composing.isValid && !composing.isCollapsed;

    var publish =
        !wasComposing &&
        !nowComposing &&
        (startUtf16 != endUtf16 || replacement.isNotEmpty);
    if (!wasComposing && nowComposing) {
      _document.beginPreedit(blockId);
      // Capture current block selection before entering Preedit so conceal
      // ranges remain frozen during IME composition (LP-1).
      _frozenProjectionSelection =
          _document.selectionRangeInBlock(blockId) ??
          SourceRange(startUtf16, endUtf16);
    }

    var remapped = false;
    if (startUtf16 != endUtf16 || replacement.isNotEmpty) {
      remapped = _document.replaceBlockText(
        blockId,
        startUtf16,
        endUtf16,
        replacement,
        newCaretUtf16: selectionExtentUtf16,
        newAnchorUtf16: selectionBaseUtf16,
        coalesce: !nowComposing && replacement.length <= 1,
        timestampMs: DateTime.now().millisecondsSinceEpoch,
      );
    }

    final updatedBlock = _document.blockById(blockId);
    if (!remapped && updatedBlock != null) {
      final maxLen = updatedBlock.source.length;
      final base = UtfOffsetConverter.clampUtf16Boundary(
        updatedBlock.source,
        selectionBaseUtf16.clamp(0, maxLen),
      );
      final extent = UtfOffsetConverter.clampUtf16Boundary(
        updatedBlock.source,
        selectionExtentUtf16.clamp(0, maxLen),
      );
      _document.setSelection(
        DocSelection(
          anchor: DocPos(blockId: blockId, utf16Offset: base),
          focus: DocPos(blockId: blockId, utf16Offset: extent),
        ),
      );

      if (nowComposing) {
        final cs = UtfOffsetConverter.clampUtf16Boundary(
          updatedBlock.source,
          composing.start.clamp(0, maxLen),
        );
        final ce = UtfOffsetConverter.clampUtf16Boundary(
          updatedBlock.source,
          composing.end.clamp(cs, maxLen),
        );
        _composingBlockId = blockId;
        _composingRange = ce > cs
            ? TextRange(start: cs, end: ce)
            : TextRange.empty;
        if (!isComposing) publish = _clearComposingState(commit: true);
      } else if (wasComposing) {
        publish = _clearComposingState(commit: true);
      }
    } else {
      _clearComposingState();
    }

    _linkPrompt = null;
    if (isComposing) {
      // Never pop or keep completion open during IME Preedit (LP-1 / LP-4).
      _completion = null;
    } else {
      _refreshCompletion();
    }

    sw.stop();
    lastEditLatencyUs = sw.elapsedMicroseconds;
    notifyListeners();
    if (publish) {
      onDocumentEdited?.call(_document.snapshot());
    }
    if (syncPlatform || remapped) {
      onSyncPlatformInput?.call();
    }
  }

  /// Updates selection and composing range from platform non-text delta.
  void updateSelectionAndComposingFromIme({
    required int blockId,
    required int baseUtf16,
    required int extentUtf16,
    required TextRange composing,
  }) {
    final block = _document.blockById(blockId);
    if (block == null) {
      return;
    }
    if (isComposing && _composingBlockId != blockId) _clearComposingState();
    if (composing.isValid && !composing.isCollapsed && !isComposing) {
      _document.beginPreedit(blockId);
      _frozenProjectionSelection = _document.selectionRangeInBlock(blockId);
    }
    final maxLen = block.source.length;
    final base = UtfOffsetConverter.clampUtf16Boundary(
      block.source,
      baseUtf16.clamp(0, maxLen),
    );
    final extent = UtfOffsetConverter.clampUtf16Boundary(
      block.source,
      extentUtf16.clamp(0, maxLen),
    );
    _document.setSelection(
      DocSelection(
        anchor: DocPos(blockId: blockId, utf16Offset: base),
        focus: DocPos(blockId: blockId, utf16Offset: extent),
      ),
    );
    if (composing.isValid && !composing.isCollapsed) {
      final cs = composing.start.clamp(0, maxLen);
      final ce = composing.end.clamp(cs, maxLen);
      _composingBlockId = blockId;
      _composingRange = ce > cs
          ? TextRange(start: cs, end: ce)
          : TextRange.empty;
      _completion = null;
    } else {
      _composingRange = TextRange.empty;
    }
    final publish = !isComposing && _clearComposingState(commit: true);
    if (!isComposing) _refreshCompletion();
    notifyListeners();
    if (publish) onDocumentEdited?.call(_document.snapshot());
  }

  /// Splits the current block at caret (Enter), respecting IME Preedit guard.
  void splitBlockAtCaret() {
    if (_mode == ViewMode.reading || isComposing) {
      return;
    }
    final sw = Stopwatch()..start();
    if (!_document.selection.isCollapsed) {
      _document.replaceSelection('\n');
    } else {
      _document.splitBlockAt(_document.selection.focus);
    }
    _clearComposingState();
    _completion = null;
    _linkPrompt = null;
    sw.stop();
    lastEditLatencyUs = sw.elapsedMicroseconds;
    notifyListeners();
    onDocumentEdited?.call(_document.snapshot());
    onSyncPlatformInput?.call();
  }

  /// Merges the active block with the previous block (Backspace at offset 0).
  bool mergeActiveBlockWithPrevious() {
    if (_mode == ViewMode.reading || isComposing) {
      return false;
    }
    final sw = Stopwatch()..start();
    final merged = _document.mergeWithPrevious(
      _document.selection.focus.blockId,
    );
    if (merged) {
      _clearComposingState();
      _refreshCompletion();
      sw.stop();
      lastEditLatencyUs = sw.elapsedMicroseconds;
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return merged;
  }

  /// Performs Backspace on the current selection (single- or cross-block).
  bool backspace() {
    if (_mode == ViewMode.reading || isComposing) {
      return false;
    }
    final sw = Stopwatch()..start();
    final changed = _document.backspace();
    if (changed) {
      _clearComposingState();
      _refreshCompletion();
      sw.stop();
      lastEditLatencyUs = sw.elapsedMicroseconds;
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return changed;
  }

  /// Deletes the current selection (single- or cross-block).
  void deleteSelection() {
    if (_mode == ViewMode.reading || isComposing) {
      return;
    }
    if (_document.selection.isCollapsed) {
      return;
    }
    _document.deleteSelection();
    _clearComposingState();
    _refreshCompletion();
    notifyListeners();
    onDocumentEdited?.call(_document.snapshot());
    onSyncPlatformInput?.call();
  }

  /// Replaces the current selection (single- or cross-block) with [text].
  void replaceSelection(String text, {DocSelection? range}) {
    if (_mode == ViewMode.reading || isComposing) {
      return;
    }
    final sw = Stopwatch()..start();
    _document.replaceSelection(text, range: range);
    _clearComposingState();
    _refreshCompletion();
    sw.stop();
    lastEditLatencyUs = sw.elapsedMicroseconds;
    notifyListeners();
    onDocumentEdited?.call(_document.snapshot());
    onSyncPlatformInput?.call();
  }

  /// Returns exact lossless raw Markdown for the current selection (LP-3).
  String copySelectedMarkdown() => _document.selectedMarkdown();

  /// Cuts the current selection and returns the lossless raw Markdown (LP-3).
  String cutSelectedMarkdown() {
    final md = _document.selectedMarkdown();
    if (md.isNotEmpty && _mode != ViewMode.reading) {
      deleteSelection();
    }
    return md;
  }

  /// Flips `[ ]` <-> `[x]` in a task item's source with Undo support (LP-4).
  bool toggleTaskCheckbox(int blockId) {
    if (_mode == ViewMode.reading || isComposing) {
      return false;
    }
    final changed = _document.toggleTaskCheckbox(blockId);
    if (changed) {
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return changed;
  }

  /// Toggles visual collapsed state of a Callout block.
  void toggleCalloutCollapsed(int blockId) {
    _calloutCollapsed[blockId] = !(_calloutCollapsed[blockId] ?? false);
    notifyListeners();
  }

  /// Toggles a GFM table between native cell grid and raw Markdown source.
  void toggleTableSourceMode(int blockId) {
    if (_tableSourceExpanded.contains(blockId)) {
      _tableSourceExpanded.remove(blockId);
    } else {
      _tableSourceExpanded.add(blockId);
    }
    notifyListeners();
  }

  /// Updates a single cell in a GFM table and records an undoable edit.
  bool updateTableCell(int blockId, int row, int col, String value) {
    if (_mode == ViewMode.reading || isComposing) {
      return false;
    }
    final changed = _document.updateTableCell(blockId, row, col, value);
    if (changed) {
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return changed;
  }

  /// Moves completion highlight up/down (blocked during IME composing).
  bool moveCompletionSelection(int delta) {
    final session = _completion;
    if (isComposing || session == null || session.items.isEmpty) {
      return false;
    }
    final nextIdx = (session.selectedIndex + delta) % session.items.length;
    _completion = session.copyWith(
      selectedIndex: nextIdx < 0 ? nextIdx + session.items.length : nextIdx,
    );
    notifyListeners();
    return true;
  }

  /// Accepts the highlighted (or explicitly chosen) completion candidate (LP-4).
  ///
  /// Inserts the complete wikilink/snippet and places the caret past the
  /// closing syntax so Live Preview immediately collapses `[[...]]` markers!
  bool acceptCompletion([CompletionItem? chosen]) {
    final session = _completion;
    if (isComposing || session == null || session.items.isEmpty) {
      return false;
    }
    final item =
        chosen ??
        session.items[session.selectedIndex.clamp(0, session.items.length - 1)];
    _document.replaceBlockText(
      session.blockId,
      session.triggerStartUtf16,
      session.queryEndUtf16,
      item.insertText,
      newCaretUtf16: session.triggerStartUtf16 + item.insertText.length,
    );
    _completion = null;
    notifyListeners();
    onDocumentEdited?.call(_document.snapshot());
    onSyncPlatformInput?.call();
    return true;
  }

  void dismissCompletion() {
    if (_completion == null) {
      return;
    }
    _completion = null;
    notifyListeners();
  }

  /// Handles tapping on a projected link/wikilink (LP-4):
  /// - In `Reading` mode: jumps directly.
  /// - In `LivePreview` mode: opens the lightweight "跳转 / 编辑" quick action bar.
  void handleLinkTap({
    required int blockId,
    required ProjectedLink link,
    required int tapOffsetUtf16,
  }) {
    if (_mode == ViewMode.reading) {
      navigateToLink(link);
      return;
    }
    _linkPrompt = LinkActionPrompt(
      blockId: blockId,
      link: link,
      tapOffsetUtf16: tapOffsetUtf16,
    );
    notifyListeners();
  }

  void navigateToLink(ProjectedLink link) {
    _lastNavigatedLink = link.target;
    _linkPrompt = null;
    notifyListeners();
    onNavigateLink?.call(link);
  }

  void editPromptedLink() {
    final prompt = _linkPrompt;
    if (prompt == null) {
      return;
    }
    _linkPrompt = null;
    setCaret(prompt.blockId, prompt.tapOffsetUtf16, syncPlatform: true);
  }

  void dismissLinkPrompt() {
    if (_linkPrompt == null) {
      return;
    }
    _linkPrompt = null;
    notifyListeners();
  }

  /// Unified cross-block Undo (LP-3).
  bool undo() {
    if (_mode == ViewMode.reading) {
      return false;
    }
    if (isComposing) {
      _clearComposingState();
      notifyListeners();
      onSyncPlatformInput?.call();
      return true;
    }
    final ok = _document.undo();
    if (ok) {
      _refreshCompletion();
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return ok;
  }

  /// Unified cross-block Redo (LP-3).
  bool redo() {
    if (_mode == ViewMode.reading || isComposing) {
      return false;
    }
    _clearComposingState();
    final ok = _document.redo();
    if (ok) {
      _refreshCompletion();
      notifyListeners();
      onDocumentEdited?.call(_document.snapshot());
      onSyncPlatformInput?.call();
    }
    return ok;
  }

  /// Moves caret horizontally by one code point (or collapses selection),
  /// crossing block boundaries seamlessly.
  void moveHorizontal(int direction, {bool extendSelection = false}) {
    if (isComposing) {
      return;
    }
    final sel = _document.selection;
    if (!extendSelection && !sel.isCollapsed) {
      final (start, end) = _document.orderedEndpoints(sel);
      setSelection(DocSelection.collapsed(direction < 0 ? start : end));
      return;
    }
    final focus = sel.focus;
    final idx = _document.indexOfBlock(focus.blockId);
    if (idx < 0) {
      return;
    }
    final block = _document.blockAt(idx);
    DocPos nextFocus;
    if (direction < 0) {
      if (focus.utf16Offset > 0) {
        nextFocus = DocPos(
          blockId: block.id,
          utf16Offset: UtfOffsetConverter.prevCodePointOffset(
            block.source,
            focus.utf16Offset,
          ),
        );
      } else if (idx > 0) {
        final prev = _document.blockAt(idx - 1);
        nextFocus = DocPos(blockId: prev.id, utf16Offset: prev.source.length);
      } else {
        nextFocus = focus;
      }
    } else {
      if (focus.utf16Offset < block.source.length) {
        nextFocus = DocPos(
          blockId: block.id,
          utf16Offset: UtfOffsetConverter.nextCodePointOffset(
            block.source,
            focus.utf16Offset,
          ),
        );
      } else if (idx + 1 < _document.blockCount) {
        final next = _document.blockAt(idx + 1);
        nextFocus = DocPos(blockId: next.id, utf16Offset: 0);
      } else {
        nextFocus = focus;
      }
    }
    setSelection(
      extendSelection
          ? DocSelection(anchor: sel.anchor, focus: nextFocus)
          : DocSelection.collapsed(nextFocus),
    );
  }

  bool _clearComposingState({bool commit = false}) {
    _composingBlockId = null;
    _composingRange = TextRange.empty;
    _frozenProjectionSelection = null;
    return _document.finishPreedit(commit: commit);
  }

  void _initDefaultCalloutCollapseStates() {
    for (final b in _document.blocks) {
      if (b.kind == BlockKind.callout && b.metadata.calloutFold == '-') {
        _calloutCollapsed[b.id] = true;
      }
    }
  }

  void _refreshCompletion() {
    if (_mode == ViewMode.reading ||
        isComposing ||
        !_document.selection.isCollapsed) {
      _completion = null;
      return;
    }
    final focus = _document.selection.focus;
    final block = _document.blockById(focus.blockId);
    if (block == null ||
        block.kind == BlockKind.codeFence ||
        block.kind == BlockKind.mermaidBlock ||
        block.kind == BlockKind.mathBlock) {
      _completion = null;
      return;
    }
    final caret = focus.utf16Offset.clamp(0, block.source.length);
    final before = block.source.substring(0, caret);

    // 1. Check `[[` wikilink trigger on current line.
    final lastLineBreak = before.lastIndexOf('\n');
    final lineStart = lastLineBreak + 1;
    final linePrefix = before.substring(lineStart);
    final openWiki = linePrefix.lastIndexOf('[[');
    if (openWiki != -1) {
      final afterOpen = linePrefix.substring(openWiki + 2);
      if (!afterOpen.contains(']]') && !afterOpen.contains('[')) {
        final sw = Stopwatch()..start();
        final q = afterOpen.toLowerCase();
        final filtered = _wikilinkCatalog.where((item) {
          if (q.isEmpty) {
            return true;
          }
          return item.id.toLowerCase().contains(q) ||
              item.label.toLowerCase().contains(q) ||
              item.subtitle.toLowerCase().contains(q);
        }).toList();
        sw.stop();
        lastCompletionFilterUs = sw.elapsedMicroseconds;
        _completion = CompletionSession(
          kind: CompletionKind.wikilink,
          blockId: block.id,
          triggerStartUtf16: lineStart + openWiki,
          queryEndUtf16: caret,
          query: afterOpen,
          items: filtered,
          selectedIndex: 0,
          filterElapsedUs: sw.elapsedMicroseconds,
        );
        return;
      }
    }

    // 2. Check `/` slash command trigger at line start or after space.
    final lastSlash = linePrefix.lastIndexOf('/');
    if (lastSlash != -1) {
      final atStartOrSpace = lastSlash == 0 || linePrefix[lastSlash - 1] == ' ';
      final afterSlash = linePrefix.substring(lastSlash + 1);
      if (atStartOrSpace &&
          !afterSlash.contains(' ') &&
          !afterSlash.contains('/')) {
        final sw = Stopwatch()..start();
        final q = afterSlash.toLowerCase();
        final filtered = defaultSlashCommands.where((item) {
          if (q.isEmpty) {
            return true;
          }
          return item.id.toLowerCase().contains(q) ||
              item.label.toLowerCase().contains(q);
        }).toList();
        sw.stop();
        lastCompletionFilterUs = sw.elapsedMicroseconds;
        if (filtered.isNotEmpty) {
          _completion = CompletionSession(
            kind: CompletionKind.slash,
            blockId: block.id,
            triggerStartUtf16: lineStart + lastSlash,
            queryEndUtf16: caret,
            query: afterSlash,
            items: filtered,
            selectedIndex: 0,
            filterElapsedUs: sw.elapsedMicroseconds,
          );
          return;
        }
      }
    }

    _completion = null;
  }
}
