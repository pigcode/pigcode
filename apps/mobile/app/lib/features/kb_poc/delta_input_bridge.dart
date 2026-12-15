import 'package:flutter/services.dart';

import 'document_model.dart';
import 'editor_controller.dart';
import 'utf_offset.dart';

/// Leading zero-width space sentinel prepended whenever the active block is not
/// block 0, allowing iOS/Android soft keyboards to deliver a Backspace delta at
/// column 0 (triggering block merge) without tearing down `TextInputConnection`.
const String kLeadingSentinel = '\u200B';

/// Placeholder window synced to the platform while a cross-block selection is
/// active so typing, Backspace, or Enter replaces the entire selection over the
/// SAME `TextInputConnection`.
const String kMultiBlockPlaceholder = '\u200B\u200B';

/// Document-level single [DeltaTextInputClient] bridging one persistent
/// `TextInputConnection` (with `enableDeltaModel: true`) to [KbEditorController].
///
/// Guarantees LP-1:
/// - Pressing Enter to split blocks, Backspace at offset 0 to merge blocks, or
///   tapping a different paragraph NEVER closes/recreates `TextInputConnection`.
/// - Active Chinese IME composing state is preserved without offset drift and
///   shields Enter/Esc/Up/Down/Tab from splitting blocks or triggering `[[`.
/// - Vendor Android IME full-replacement desyncs fall back cleanly to minimal
///   LCS / prefix-suffix diff (R3).
class KbDeltaInputBridge with DeltaTextInputClient {
  KbDeltaInputBridge({required this.controller});

  final KbEditorController controller;

  TextInputConnection? _connection;
  TextEditingValue? _lastSyncedValue;

  /// Active window tracking.
  int? _windowBlockId;
  int _leadingSentinelLen = 0;
  bool _isMultiBlockWindow = false;
  bool _applyingPlatformDelta = false;

  /// Connection lifecycle counters for automated LP-1 assertions.
  int connectionOpenCount = 0;
  int connectionCloseCount = 0;
  int setEditingStateCount = 0;
  int deltaEventCount = 0;
  int lcsFallbackCount = 0;

  bool get isAttached => _connection != null && _connection!.attached;
  int get leadingSentinelLen => _leadingSentinelLen;
  bool get isMultiBlockWindow => _isMultiBlockWindow;

  @override
  TextEditingValue? get currentTextEditingValue => _lastSyncedValue;

  @override
  AutofillScope? get currentAutofillScope => null;

  /// Attaches the single document-level `TextInputConnection` if not already
  /// attached, or refreshes editing state on the EXISTING connection.
  void openOrSyncConnection() {
    if (controller.mode == ViewMode.reading) {
      closeConnection();
      return;
    }
    if (_connection == null || !_connection!.attached) {
      _connection = TextInput.attach(
        this,
        const TextInputConfiguration(
          enableDeltaModel: true,
          inputType: TextInputType.multiline,
          inputAction: TextInputAction.newline,
          autocorrect: true,
          enableSuggestions: true,
          smartDashesType: SmartDashesType.disabled,
          smartQuotesType: SmartQuotesType.disabled,
        ),
      );
      connectionOpenCount += 1;
      syncToPlatform(force: true);
      _connection!.show();
    } else {
      syncToPlatform();
      _connection!.show();
    }
  }

  /// Closes the connection ONLY when focus genuinely leaves the editor,
  /// reading mode is entered, or the widget is disposed.
  void closeConnection() {
    if (_connection != null && _connection!.attached) {
      _connection!.close();
      connectionCloseCount += 1;
    }
    _connection = null;
    _lastSyncedValue = null;
    _windowBlockId = null;
    _leadingSentinelLen = 0;
    _isMultiBlockWindow = false;
  }

  /// Synchronizes the active block (or multi-block selection sentinel) to the
  /// existing `TextInputConnection` via `setEditingState` without reconnecting.
  void syncToPlatform({bool force = false}) {
    if (_applyingPlatformDelta) {
      return;
    }
    if (controller.mode == ViewMode.reading) {
      closeConnection();
      return;
    }
    if (_connection == null || !_connection!.attached) {
      return;
    }

    final nextValue = _buildWindowValue();
    if (!force && _lastSyncedValue == nextValue) {
      return;
    }
    _lastSyncedValue = nextValue;
    _connection!.setEditingState(nextValue);
    setEditingStateCount += 1;
  }

  TextEditingValue _buildWindowValue() {
    final doc = controller.document;
    final sel = doc.selection;

    if (sel.isMultiBlock) {
      _isMultiBlockWindow = true;
      _windowBlockId = sel.focus.blockId;
      _leadingSentinelLen = 0;
      return const TextEditingValue(
        text: kMultiBlockPlaceholder,
        selection: TextSelection(baseOffset: 0, extentOffset: 2),
        composing: TextRange.empty,
      );
    }

    _isMultiBlockWindow = false;
    final blockId = sel.focus.blockId;
    final idx = doc.indexOfBlock(blockId);
    final block = doc.blockById(blockId) ?? doc.blockAt(0);
    _windowBlockId = block.id;
    _leadingSentinelLen = idx > 0 ? kLeadingSentinel.length : 0;

    final windowText = _leadingSentinelLen > 0
        ? '$kLeadingSentinel${block.source}'
        : block.source;

    final base = (_leadingSentinelLen + sel.anchor.utf16Offset).clamp(
      _leadingSentinelLen,
      windowText.length,
    );
    final extent = (_leadingSentinelLen + sel.focus.utf16Offset).clamp(
      _leadingSentinelLen,
      windowText.length,
    );

    final blockComposing = controller.composingRangeForBlock(block.id);
    final windowComposing =
        blockComposing != null &&
            blockComposing.isValid &&
            !blockComposing.isCollapsed
        ? TextRange(
            start: (_leadingSentinelLen + blockComposing.start).clamp(
              _leadingSentinelLen,
              windowText.length,
            ),
            end: (_leadingSentinelLen + blockComposing.end).clamp(
              _leadingSentinelLen,
              windowText.length,
            ),
          )
        : TextRange.empty;

    return TextEditingValue(
      text: windowText,
      selection: TextSelection(baseOffset: base, extentOffset: extent),
      composing: windowComposing,
    );
  }

  @override
  void updateEditingValueWithDeltas(List<TextEditingDelta> textEditingDeltas) {
    if (controller.mode == ViewMode.reading || textEditingDeltas.isEmpty) {
      return;
    }
    deltaEventCount += textEditingDeltas.length;
    // One platform transaction may include the paste, new selection and a
    // composing update against the original window. Once split, that window
    // no longer exists. Apply its final value once, before moving the caret.
    if (textEditingDeltas.length > 1 &&
        (_isMultiBlockWindow || textEditingDeltas.any(_changesLines))) {
      final last = textEditingDeltas.last;
      updateEditingValue(last.apply(TextEditingValue(text: last.oldText)));
      return;
    }
    _applyingPlatformDelta = true;
    var needsResync = false;

    try {
      for (final delta in textEditingDeltas) {
        if (_isMultiBlockWindow) {
          needsResync = _handleMultiBlockDelta(delta) || needsResync;
          continue;
        }
        final count = controller.document.blockCount;
        final resync = _handleSingleBlockDelta(delta);
        needsResync =
            needsResync ||
            resync ||
            count != controller.document.blockCount ||
            controller.selection.isMultiBlock ||
            _windowBlockId != controller.selection.focus.blockId;
      }
    } finally {
      _applyingPlatformDelta = false;
    }

    if (needsResync) {
      syncToPlatform(force: true);
    }
  }

  static bool _changesLines(TextEditingDelta delta) => switch (delta) {
    TextEditingDeltaInsertion(:final textInserted) => textInserted.contains(
      '\n',
    ),
    TextEditingDeltaReplacement(:final replacementText) =>
      replacementText.contains('\n'),
    _ => false,
  };

  bool _handleMultiBlockDelta(TextEditingDelta delta) {
    if (delta is TextEditingDeltaInsertion) {
      if (delta.textInserted == '\n') {
        controller.splitBlockAtCaret();
      } else {
        controller.replaceSelection(delta.textInserted);
      }
      return true;
    }
    if (delta is TextEditingDeltaDeletion) {
      controller.deleteSelection();
      return true;
    }
    if (delta is TextEditingDeltaReplacement) {
      if (delta.replacementText == '\n') {
        controller.splitBlockAtCaret();
      } else {
        controller.replaceSelection(delta.replacementText);
      }
      return true;
    }
    return false;
  }

  bool _handleSingleBlockDelta(TextEditingDelta delta) {
    final doc = controller.document;
    final blockId = _windowBlockId ?? doc.selection.focus.blockId;
    final block = doc.blockById(blockId);
    if (block == null) {
      return true;
    }
    final expectedWindow = _leadingSentinelLen > 0
        ? '$kLeadingSentinel${block.source}'
        : block.source;

    // R3 fallback: if vendor IME sent a delta whose oldText disagrees with our
    // synced window, compute minimal diff against the resulting text.
    if (delta.oldText != expectedWindow) {
      final applied = delta.apply(
        TextEditingValue(
          text: delta.oldText,
          selection: delta.selection,
          composing: delta.composing,
        ),
      );
      return _applyDiffFallback(
        blockId: blockId,
        expectedWindow: expectedWindow,
        nextWindowText: applied.text,
        nextSelection: applied.selection,
        nextComposing: applied.composing,
      );
    }

    if (delta is TextEditingDeltaInsertion) {
      final insOffset = delta.insertionOffset;
      final inserted = delta.textInserted;
      final composingBlock = _mapComposingToBlock(delta.composing);
      final isComposingNow =
          composingBlock.isValid && !composingBlock.isCollapsed;

      // Guard: never allow text to land before leading sentinel.
      final needsSentinelFix = insOffset < _leadingSentinelLen;
      final blockOffset = (insOffset - _leadingSentinelLen).clamp(
        0,
        block.source.length,
      );

      if (inserted == '\n' && !isComposingNow && !controller.isComposing) {
        if (controller.completion != null &&
            controller.completion!.items.isNotEmpty) {
          controller.acceptCompletion();
        } else {
          controller.setCaret(blockId, blockOffset, syncPlatform: false);
          controller.splitBlockAtCaret();
        }
        return true;
      }

      final nextWindowText = delta
          .apply(TextEditingValue(text: expectedWindow))
          .text;
      final base = (delta.selection.baseOffset - _leadingSentinelLen).clamp(
        0,
        block.source.length + inserted.length,
      );
      final extent = (delta.selection.extentOffset - _leadingSentinelLen).clamp(
        0,
        block.source.length + inserted.length,
      );

      controller.applyImeEdit(
        blockId: blockId,
        startUtf16: blockOffset,
        endUtf16: blockOffset,
        replacement: inserted,
        selectionBaseUtf16: base,
        selectionExtentUtf16: extent,
        composing: composingBlock,
      );

      _lastSyncedValue = TextEditingValue(
        text: nextWindowText,
        selection: delta.selection,
        composing: delta.composing,
      );
      return needsSentinelFix;
    }

    if (delta is TextEditingDeltaDeletion) {
      final delRange = delta.deletedRange;
      final composingBlock = _mapComposingToBlock(delta.composing);

      // Leading sentinel deleted -> Backspace at column 0 -> merge with previous block!
      if (_leadingSentinelLen > 0 && delRange.start < _leadingSentinelLen) {
        if (!controller.isComposing) {
          if (delRange.end > _leadingSentinelLen) {
            final extraEnd = (delRange.end - _leadingSentinelLen).clamp(
              0,
              block.source.length,
            );
            controller.applyImeEdit(
              blockId: blockId,
              startUtf16: 0,
              endUtf16: extraEnd,
              replacement: '',
              selectionBaseUtf16: 0,
              selectionExtentUtf16: 0,
              composing: TextRange.empty,
            );
          }
          controller.mergeActiveBlockWithPrevious();
        }
        return true;
      }

      final a = (delRange.start - _leadingSentinelLen).clamp(
        0,
        block.source.length,
      );
      final b = (delRange.end - _leadingSentinelLen).clamp(
        a,
        block.source.length,
      );
      final newLen = block.source.length - (b - a);
      final base = (delta.selection.baseOffset - _leadingSentinelLen).clamp(
        0,
        newLen,
      );
      final extent = (delta.selection.extentOffset - _leadingSentinelLen).clamp(
        0,
        newLen,
      );

      controller.applyImeEdit(
        blockId: blockId,
        startUtf16: a,
        endUtf16: b,
        replacement: '',
        selectionBaseUtf16: base,
        selectionExtentUtf16: extent,
        composing: composingBlock,
      );

      final nextWindowText = delta
          .apply(TextEditingValue(text: expectedWindow))
          .text;
      _lastSyncedValue = TextEditingValue(
        text: nextWindowText,
        selection: delta.selection,
        composing: delta.composing,
      );
      return false;
    }

    if (delta is TextEditingDeltaReplacement) {
      final repRange = delta.replacedRange;
      var repText = delta.replacementText;
      final composingBlock = _mapComposingToBlock(delta.composing);
      final isComposingNow =
          composingBlock.isValid && !composingBlock.isCollapsed;

      var rangeStart = repRange.start;
      final rangeEnd = repRange.end;

      // Handle leading sentinel touched by replacement delta.
      if (_leadingSentinelLen > 0 && rangeStart < _leadingSentinelLen) {
        if (repText.startsWith(kLeadingSentinel)) {
          rangeStart += _leadingSentinelLen;
          repText = repText.substring(_leadingSentinelLen);
        } else if (repText.isEmpty && rangeEnd == _leadingSentinelLen) {
          if (!isComposingNow && !controller.isComposing) {
            controller.mergeActiveBlockWithPrevious();
          }
          return true;
        } else {
          // Vendor IME replaced the whole buffer omitting our leading sentinel.
          final applied = delta.apply(TextEditingValue(text: expectedWindow));
          return _applyDiffFallback(
            blockId: blockId,
            expectedWindow: expectedWindow,
            nextWindowText: applied.text,
            nextSelection: delta.selection,
            nextComposing: delta.composing,
          );
        }
      }

      final a = (rangeStart - _leadingSentinelLen).clamp(
        0,
        block.source.length,
      );
      final b = (rangeEnd - _leadingSentinelLen).clamp(a, block.source.length);

      if (repText == '\n' && !isComposingNow && !controller.isComposing) {
        controller.setSelection(
          DocSelection(
            anchor: DocPos(blockId: blockId, utf16Offset: a),
            focus: DocPos(blockId: blockId, utf16Offset: b),
          ),
          syncPlatform: false,
        );
        controller.splitBlockAtCaret();
        return true;
      }

      final newLen = block.source.length - (b - a) + repText.length;
      final base = (delta.selection.baseOffset - _leadingSentinelLen).clamp(
        0,
        newLen,
      );
      final extent = (delta.selection.extentOffset - _leadingSentinelLen).clamp(
        0,
        newLen,
      );

      controller.applyImeEdit(
        blockId: blockId,
        startUtf16: a,
        endUtf16: b,
        replacement: repText,
        selectionBaseUtf16: base,
        selectionExtentUtf16: extent,
        composing: composingBlock,
      );

      final nextWindowText = delta
          .apply(TextEditingValue(text: expectedWindow))
          .text;
      _lastSyncedValue = TextEditingValue(
        text: nextWindowText,
        selection: delta.selection,
        composing: delta.composing,
      );
      return false;
    }

    if (delta is TextEditingDeltaNonTextUpdate) {
      final clampedBase = (delta.selection.baseOffset - _leadingSentinelLen)
          .clamp(0, block.source.length);
      final clampedExtent = (delta.selection.extentOffset - _leadingSentinelLen)
          .clamp(0, block.source.length);
      final composingBlock = _mapComposingToBlock(delta.composing);
      controller.updateSelectionAndComposingFromIme(
        blockId: blockId,
        baseUtf16: clampedBase,
        extentUtf16: clampedExtent,
        composing: composingBlock,
      );
      final touchedSentinel =
          _leadingSentinelLen > 0 &&
          (delta.selection.baseOffset < _leadingSentinelLen ||
              delta.selection.extentOffset < _leadingSentinelLen);
      if (!touchedSentinel) {
        _lastSyncedValue = TextEditingValue(
          text: expectedWindow,
          selection: delta.selection,
          composing: delta.composing,
        );
      }
      return touchedSentinel;
    }

    return false;
  }

  /// Minimal prefix-suffix + LCS diff fallback (R3) when vendor Android IMEs
  /// emit full-buffer replacements or out-of-sync `oldText`.
  bool _applyDiffFallback({
    required int blockId,
    required String expectedWindow,
    required String nextWindowText,
    required TextSelection nextSelection,
    required TextRange nextComposing,
  }) {
    lcsFallbackCount += 1;
    final oldBody = _stripLeadingSentinel(expectedWindow);
    final hadSentinelInNext =
        _leadingSentinelLen > 0 && nextWindowText.startsWith(kLeadingSentinel);
    final newBody = hadSentinelInNext
        ? nextWindowText.substring(_leadingSentinelLen)
        : nextWindowText;
    final nextShift = hadSentinelInNext ? _leadingSentinelLen : 0;

    // Detect sentinel-only deletion -> Backspace at block start!
    if (_leadingSentinelLen > 0 &&
        !hadSentinelInNext &&
        newBody == oldBody &&
        !controller.isComposing) {
      controller.mergeActiveBlockWithPrevious();
      return true;
    }

    final diff = computeMinimalDiff(oldBody, newBody);
    final base = (nextSelection.baseOffset - nextShift).clamp(
      0,
      newBody.length,
    );
    final extent = (nextSelection.extentOffset - nextShift).clamp(
      0,
      newBody.length,
    );
    final composing = nextComposing.isValid && !nextComposing.isCollapsed
        ? TextRange(
            start: (nextComposing.start - nextShift).clamp(0, newBody.length),
            end: (nextComposing.end - nextShift).clamp(0, newBody.length),
          )
        : TextRange.empty;

    final beforeCount = controller.document.blockCount;
    controller.applyImeEdit(
      blockId: blockId,
      startUtf16: diff.start,
      endUtf16: diff.oldEnd,
      replacement: diff.inserted,
      selectionBaseUtf16: base,
      selectionExtentUtf16: extent,
      composing: composing,
    );
    if ((!hadSentinelInNext && _leadingSentinelLen > 0) ||
        beforeCount != controller.document.blockCount ||
        controller.selection.isMultiBlock ||
        blockId != controller.selection.focus.blockId) {
      return true;
    }
    _lastSyncedValue = TextEditingValue(
      text: nextWindowText,
      selection: nextSelection,
      composing: nextComposing,
    );
    return false;
  }

  String _stripLeadingSentinel(String window) {
    if (_leadingSentinelLen > 0 && window.startsWith(kLeadingSentinel)) {
      return window.substring(_leadingSentinelLen);
    }
    return window;
  }

  TextRange _mapComposingToBlock(TextRange windowComposing) {
    if (!windowComposing.isValid || windowComposing.isCollapsed) {
      return TextRange.empty;
    }
    final start = (windowComposing.start - _leadingSentinelLen).clamp(
      0,
      1 << 30,
    );
    final end = (windowComposing.end - _leadingSentinelLen).clamp(
      start,
      1 << 30,
    );
    return end > start ? TextRange(start: start, end: end) : TextRange.empty;
  }

  @override
  void updateEditingValue(TextEditingValue value) {
    // Non-delta fallback path (R3).
    if (controller.mode == ViewMode.reading) {
      return;
    }
    _applyingPlatformDelta = true;
    var needsResync = false;
    try {
      final doc = controller.document;
      final blockId = _windowBlockId ?? doc.selection.focus.blockId;
      final block = doc.blockById(blockId);
      if (_isMultiBlockWindow) {
        if (value.text != kMultiBlockPlaceholder) {
          controller.replaceSelection(
            computeMinimalDiff(kMultiBlockPlaceholder, value.text).inserted,
          );
        }
        needsResync = true;
      } else if (block != null) {
        final expected = _leadingSentinelLen > 0
            ? '$kLeadingSentinel${block.source}'
            : block.source;
        needsResync = _applyDiffFallback(
          blockId: blockId,
          expectedWindow: expected,
          nextWindowText: value.text,
          nextSelection: value.selection,
          nextComposing: value.composing,
        );
      }
    } finally {
      _applyingPlatformDelta = false;
    }
    if (needsResync) {
      syncToPlatform(force: true);
    }
  }

  @override
  void performAction(TextInputAction action) {
    if (controller.mode == ViewMode.reading) {
      return;
    }
    // LP-1: Never split blocks or trigger completion during IME Preedit.
    if (controller.isComposing) {
      return;
    }
    if (action == TextInputAction.newline) {
      if (controller.completion != null &&
          controller.completion!.items.isNotEmpty) {
        controller.acceptCompletion();
      } else {
        controller.splitBlockAtCaret();
      }
    }
  }

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}

  @override
  void connectionClosed() {
    _connection = null;
    _lastSyncedValue = null;
    connectionCloseCount += 1;
  }

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  @override
  void performSelector(String selectorName) {
    if (controller.isComposing) {
      return;
    }
    switch (selectorName) {
      case 'deleteBackward:':
        controller.backspace();
      case 'insertNewline:':
        controller.splitBlockAtCaret();
      case 'moveLeft:':
        controller.moveHorizontal(-1);
      case 'moveRight:':
        controller.moveHorizontal(1);
      case 'selectAll:':
        controller.selectAll();
    }
  }

  @override
  void insertTextPlaceholder(Size size) {}

  @override
  void removeTextPlaceholder() {}

  @override
  void showToolbar() {}

  @override
  void insertContent(KeyboardInsertedContent content) {}

  @override
  void didChangeInputControl(
    TextInputControl? oldControl,
    TextInputControl? newControl,
  ) {}

  @override
  bool onFocusReceived() => false;

  /// Computes a minimal single-span replacement transforming [oldText] into
  /// [newText], respecting UTF-16 surrogate pair boundaries.
  static ({int start, int oldEnd, String inserted}) computeMinimalDiff(
    String oldText,
    String newText,
  ) {
    var prefix = 0;
    final minLen = oldText.length < newText.length
        ? oldText.length
        : newText.length;
    while (prefix < minLen &&
        oldText.codeUnitAt(prefix) == newText.codeUnitAt(prefix)) {
      prefix += 1;
    }
    prefix = UtfOffsetConverter.clampUtf16Boundary(oldText, prefix);

    var oldEnd = oldText.length;
    var newEnd = newText.length;
    while (oldEnd > prefix &&
        newEnd > prefix &&
        oldText.codeUnitAt(oldEnd - 1) == newText.codeUnitAt(newEnd - 1)) {
      oldEnd -= 1;
      newEnd -= 1;
    }
    oldEnd = UtfOffsetConverter.clampUtf16Boundary(oldText, oldEnd);
    newEnd = UtfOffsetConverter.clampUtf16Boundary(newText, newEnd);
    if (oldEnd < prefix) {
      oldEnd = prefix;
    }
    if (newEnd < prefix) {
      newEnd = prefix;
    }
    return (
      start: prefix,
      oldEnd: oldEnd,
      inserted: newText.substring(prefix, newEnd),
    );
  }
}
