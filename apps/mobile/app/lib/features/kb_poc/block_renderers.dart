import 'package:flutter/material.dart';

import '../../app/theme.dart';
import 'block_layout_registry.dart';
import 'document_model.dart';
import 'editor_controller.dart';
import 'projection.dart';

/// Callback invoked when a user taps a textual block at a resolved [DocPos].
typedef BlockTapCallback = void Function(
  BlockNode block,
  DocPos pos,
  ProjectedLink? hitLink,
);

/// Callback invoked when the user taps a GFM table cell to edit its value.
typedef TableCellEditCallback = void Function(
  BlockNode block,
  int row,
  int col,
  String currentValue,
);

/// Optional builder rendering a real chunked-loaded image embed preview.
typedef EmbedImageBuilder = Widget Function(BuildContext context, String target);

/// Top-level virtualized item widget rendering any [BlockNode] inside the
/// `CustomScrollView + SliverList` block stream.
class KbBlockItemWidget extends StatefulWidget {
  const KbBlockItemWidget({
    super.key,
    required this.block,
    required this.controller,
    required this.registry,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.onTapPosition,
    required this.onLongPressPosition,
    required this.onEditTableCell,
    this.embedImageBuilder,
    this.onOpenEmbedNote,
  });

  final BlockNode block;
  final KbEditorController controller;
  final BlockLayoutRegistry registry;
  final bool isEditorFocused;
  final bool caretVisible;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;
  final TableCellEditCallback onEditTableCell;
  final EmbedImageBuilder? embedImageBuilder;
  final ValueChanged<String>? onOpenEmbedNote;

  @override
  State<KbBlockItemWidget> createState() => _KbBlockItemState();

  Widget _render(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final projection = block.isTaskItem && !isEditorFocused && controller.selection.isCollapsed
        ? projectBlock(block,null,controller.mode)
        : controller.projectionForBlock(block);
    final activeSelection = controller.document.selectionRangeInBlock(block.id);
    final isBlockActive = activeSelection != null;
    final sel = controller.selection;
    final continuesAfter =
        !sel.isCollapsed &&
        controller.document.indexOfBlock(block.id) <
            controller.document.indexOfBlock(
              controller.document.orderedEndpoints().$2.blockId,
            );
    final caretOffset =
        isBlockActive &&
            sel.isCollapsed &&
            sel.focus.blockId == block.id &&
            controller.mode != ViewMode.reading
        ? sel.focus.utf16Offset
        : null;
    final composingRange = controller.composingRangeForBlock(block.id);

    Widget child;
    switch (projection.widgetKind) {
      case WidgetBlockKind.table:
        child = _KbTableBlockWidget(
          block: block,
          projection: projection,
          controller: controller,
          registry: registry,
          colors: colors,
          activeSelection: activeSelection,
          caretOffset: caretOffset,
          continuesAfter: continuesAfter,
          isEditorFocused: isEditorFocused,
          caretVisible: caretVisible,
          composingRange: composingRange,
          onTapPosition: onTapPosition,
          onLongPressPosition: onLongPressPosition,
          onEditTableCell: onEditTableCell,
        );

      case WidgetBlockKind.callout:
        child = _KbCalloutBlockWidget(
          block: block,
          projection: projection,
          controller: controller,
          registry: registry,
          colors: colors,
          activeSelection: activeSelection,
          caretOffset: caretOffset,
          continuesAfter: continuesAfter,
          isEditorFocused: isEditorFocused,
          caretVisible: caretVisible,
          composingRange: composingRange,
          onTapPosition: onTapPosition,
          onLongPressPosition: onLongPressPosition,
        );

      case WidgetBlockKind.embedImage:
      case WidgetBlockKind.embedNote:
        child = _KbEmbedBlockWidget(
          block: block,
          projection: projection,
          controller: controller,
          registry: registry,
          colors: colors,
          isBlockActive: isBlockActive,
          activeSelection: activeSelection,
          caretOffset: caretOffset,
          continuesAfter: continuesAfter,
          isEditorFocused: isEditorFocused,
          caretVisible: caretVisible,
          composingRange: composingRange,
          onTapPosition: onTapPosition,
          onLongPressPosition: onLongPressPosition,
          embedImageBuilder: embedImageBuilder,
          onOpenEmbedNote: onOpenEmbedNote,
        );

      case WidgetBlockKind.mathBlock:
        child = _KbMathBlockWidget(
          block: block,
          projection: projection,
          registry: registry,
          colors: colors,
          isBlockActive: isBlockActive,
          activeSelection: activeSelection,
          caretOffset: caretOffset,
          continuesAfter: continuesAfter,
          isEditorFocused: isEditorFocused,
          caretVisible: caretVisible,
          composingRange: composingRange,
          onTapPosition: onTapPosition,
          onLongPressPosition: onLongPressPosition,
        );

      case WidgetBlockKind.mermaidBlock:
        child = _KbMermaidBlockWidget(
          block: block,
          projection: projection,
          registry: registry,
          colors: colors,
          isBlockActive: isBlockActive,
          activeSelection: activeSelection,
          caretOffset: caretOffset,
          continuesAfter: continuesAfter,
          isEditorFocused: isEditorFocused,
          caretVisible: caretVisible,
          composingRange: composingRange,
          onTapPosition: onTapPosition,
          onLongPressPosition: onLongPressPosition,
        );

      case WidgetBlockKind.thematicBreak:
        child = _KbThematicBreakWidget(
          block: block,
          colors: colors,
          isSelected: activeSelection != null && !activeSelection.isCollapsed,
          onTap: () => onTapPosition(
            block,
            DocPos(blockId: block.id, utf16Offset: block.source.length),
            null,
          ),
        );

      case WidgetBlockKind.text:
        if (block.kind == BlockKind.codeFence &&
            controller.mode != ViewMode.source) {
          child = _KbCodeFenceBlockWidget(
            block: block,
            projection: projection,
            registry: registry,
            colors: colors,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
          );
        } else if (block.kind == BlockKind.embedBlock &&
            controller.mode != ViewMode.source) {
          child = _KbEmbedBlockWidget(
            block: block,
            projection: projection,
            controller: controller,
            registry: registry,
            colors: colors,
            isBlockActive: isBlockActive,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
            embedImageBuilder: embedImageBuilder,
            onOpenEmbedNote: onOpenEmbedNote,
          );
        } else if (block.kind == BlockKind.mathBlock &&
            controller.mode != ViewMode.source) {
          child = _KbMathBlockWidget(
            block: block,
            projection: projection,
            registry: registry,
            colors: colors,
            isBlockActive: isBlockActive,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
          );
        } else if (block.kind == BlockKind.mermaidBlock &&
            controller.mode != ViewMode.source) {
          child = _KbMermaidBlockWidget(
            block: block,
            projection: projection,
            registry: registry,
            colors: colors,
            isBlockActive: isBlockActive,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
          );
        } else {
          child = _KbTextBlockWidget(
            block: block,
            projection: projection,
            controller: controller,
            registry: registry,
            colors: colors,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
          );
        }
    }

    final verticalPad = switch (block.kind) {
      BlockKind.heading => const EdgeInsets.only(top: 12, bottom: 4),
      BlockKind.listItem => const EdgeInsets.symmetric(vertical: 2.5),
      _ => block.source.isEmpty
          ? const EdgeInsets.symmetric(vertical: 2)
          : const EdgeInsets.symmetric(vertical: 4),
    };

    return Padding(
      key: ValueKey<String>('kb-block-${block.id}'),
      padding: verticalPad,
      child: child,
    );
  }
}

/// 只在当前可见的 Sliver 子项中保留渲染结果。光标闪烁或编辑其他段落时，
/// 不必重复投影未变化的 Markdown。嵌入、表格和提示框有独立交互状态。
class _KbBlockItemState extends State<KbBlockItemWidget> {
  Widget? _inactive;
  ViewMode? _mode;

  @override
  void didUpdateWidget(covariant KbBlockItemWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.block, widget.block) ||
        !identical(oldWidget.controller, widget.controller) ||
        !identical(oldWidget.registry, widget.registry) ||
        oldWidget.onTapPosition != widget.onTapPosition ||
        oldWidget.onLongPressPosition != widget.onLongPressPosition) {
      _inactive = null;
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _inactive = null;
  }

  @override
  Widget build(BuildContext context) {
    final ctrl = widget.controller;
    final block = widget.block;
    final selection = ctrl.selection;
    if (!selection.isCollapsed ||
        selection.focus.blockId == block.id ||
        ctrl.composingRangeForBlock(block.id) != null ||
        block.kind == BlockKind.embedBlock ||
        block.kind == BlockKind.callout ||
        block.kind == BlockKind.table) {
      _inactive = null;
      return widget._render(context);
    }
    if (_mode != ctrl.mode) {
      _mode = ctrl.mode;
      _inactive = null;
    }
    return _inactive ??= widget._render(context);
  }
}

/// Core pure-Dart textual block widget rendering `RichText` + `OffsetMap` +
/// `CustomPainter` caret and continuous cross-block selection highlights.
class _KbTextBlockWidget extends StatefulWidget {
  const _KbTextBlockWidget({
    required this.block,
    required this.projection,
    required this.controller,
    required this.registry,
    required this.colors,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
    this.showTaskCheckboxControl = true,
  });

  final BlockNode block;
  final BlockProjection projection;
  final KbEditorController? controller;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;
  final bool showTaskCheckboxControl;

  @override
  State<_KbTextBlockWidget> createState() => _KbTextBlockWidgetState();
}

class _KbTextBlockWidgetState extends State<_KbTextBlockWidget> {
  final GlobalKey _blockBoxKey = GlobalKey();
  final GlobalKey _textKey = GlobalKey();
  late BlockLayoutHandle _handle;
  late DisplayProjection _display;

  bool get _renderInteractiveTaskCheckbox {
    if (!widget.showTaskCheckboxControl ||
        !widget.block.isTaskItem ||
        widget.controller?.mode == ViewMode.source) {
      return false;
    }
    return widget.projection.replacements.any(
      (r) =>
          r.kind == ReplacementKind.taskUnchecked ||
          r.kind == ReplacementKind.taskChecked,
    );
  }

  void _rebuildDisplay() {
    _display = buildDisplayProjection(
      block: widget.block,
      projection: widget.projection,
      colors: widget.colors,
      composingRange: widget.composingRange,
      omitTaskMarkerReplacement: _renderInteractiveTaskCheckbox,
    );
  }

  @override
  void initState() {
    super.initState();
    _rebuildDisplay();
    _handle = BlockLayoutHandle(
      blockId: widget.block.id,
      blockBoxKey: _blockBoxKey,
      textKey: _textKey,
      displayProjection: _display,
    );
    widget.registry.register(_handle);
  }

  @override
  void didUpdateWidget(covariant _KbTextBlockWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    _rebuildDisplay();
    if (oldWidget.block.id != widget.block.id) {
      oldWidget.registry.unregister(oldWidget.block.id, _handle);
      _handle = BlockLayoutHandle(
        blockId: widget.block.id,
        blockBoxKey: _blockBoxKey,
        textKey: _textKey,
        displayProjection: _display,
      );
      widget.registry.register(_handle);
    } else {
      _handle.displayProjection = _display;
    }
  }

  @override
  void dispose() {
    widget.registry.unregister(widget.block.id, _handle);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final hasQuoteBar = widget.projection.lineFills.any(
      (f) => f.kind == LineFillKind.quoteBar,
    );
    final indentPx = widget.block.metadata.indent * 8.0;

    final displaySelection =
        widget.activeSelection != null && !widget.activeSelection!.isCollapsed
        ? _display.offsetMap.sourceRangeToDisplay(
            widget.activeSelection!.start,
            widget.activeSelection!.end,
          )
        : null;

    final displayCaretOffset = widget.caretOffset != null
        ? _display.offsetMap.sourceToDisplay(widget.caretOffset!)
        : null;

    final richContent = GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTapUp: (details) {
        final pos = _handle.hitTestGlobal(details.globalPosition, widget.block);
        final hitLink = _handle.hitTestLinkAtSource(pos.utf16Offset);
        widget.onTapPosition(widget.block, pos, hitLink);
      },
      onLongPressStart: (details) {
        final pos = _handle.hitTestGlobal(details.globalPosition, widget.block);
        widget.onLongPressPosition(widget.block, pos);
      },
      child: ConstrainedBox(
        constraints: const BoxConstraints(minHeight: 24),
        child: CustomPaint(
          painter: _BlockSelectionPainter(
            textSpan: _display.textSpan,
            displaySelection: displaySelection,
            continuesAfter: widget.continuesAfter,
            selectionColor: widget.colors.selectionHighlight,
            textDirection: Directionality.of(context),
          ),
          foregroundPainter: _BlockCaretPainter(
            textSpan: _display.textSpan,
            displayCaretOffset: displayCaretOffset,
            showCaret:
                widget.isEditorFocused &&
                widget.caretVisible &&
                displayCaretOffset != null,
            caretColor: widget.colors.primaryBg,
            textDirection: Directionality.of(context),
          ),
          child: SizedBox(
            width: double.infinity,
            child: RichText(
              key: _textKey,
              text: _display.textSpan,
            ),
          ),
        ),
      ),
    );

    Widget content = richContent;
    if (_renderInteractiveTaskCheckbox) {
      final checked = widget.block.metadata.taskChecked ?? false;
      content = Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          GestureDetector(
            key: ValueKey<String>('kb-task-checkbox-${widget.block.id}'),
            behavior: HitTestBehavior.opaque,
            onTap: widget.controller?.mode==ViewMode.reading?null:() => widget.controller?.toggleTaskCheckbox(widget.block.id),
            child: Padding(
              padding: const EdgeInsets.only(top: 3, right: 10,bottom:5),
              child: Container(
                width: 18,
                height: 18,
                decoration: BoxDecoration(
                  color: checked ? widget.colors.primaryBg : Colors.transparent,
                  borderRadius: BorderRadius.circular(4),
                  border: Border.all(
                    color: checked
                        ? widget.colors.primaryBg
                        : widget.colors.textMuted,
                    width: 1.2,
                  ),
                ),
                alignment: Alignment.center,
                child: checked
                    ? Icon(
                        Icons.check_rounded,
                        size: 13,
                        color: widget.colors.primaryFg,
                      )
                    : null,
              ),
            ),
          ),
          Expanded(child: richContent),
        ],
      );
    }

    if (hasQuoteBar) {
      content = Container(
        decoration: BoxDecoration(
          border: Border(
            left: BorderSide(color: widget.colors.controlBorder, width: 2.5),
          ),
        ),
        padding: const EdgeInsets.only(left: 12),
        child: content,
      );
    }

    if (indentPx > 0) {
      content = Padding(
        padding: EdgeInsets.only(left: indentPx),
        child: content,
      );
    }

    return KeyedSubtree(key: _blockBoxKey, child: content);
  }
}

class _BlockSelectionPainter extends CustomPainter {
  _BlockSelectionPainter({
    required this.textSpan,
    required this.displaySelection,
    required this.continuesAfter,
    required this.selectionColor,
    required this.textDirection,
  });

  final TextSpan textSpan;
  final TextRange? displaySelection;
  final bool continuesAfter;
  final Color selectionColor;
  final TextDirection textDirection;

  @override
  void paint(Canvas canvas, Size size) {
    final sel = displaySelection;
    if (sel == null || sel.isCollapsed) {
      return;
    }
    final painter = TextPainter(text: textSpan, textDirection: textDirection)
      ..layout(maxWidth: size.width);
    final boxes = painter.getBoxesForSelection(
      TextSelection(baseOffset: sel.start, extentOffset: sel.end),
    );
    final paint = Paint()..color = selectionColor;
    if (boxes.isEmpty) {
      canvas.drawRect(Rect.fromLTWH(0, 0, size.width, size.height), paint);
      return;
    }
    for (final b in boxes) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(b.toRect(), const Radius.circular(2)),
        paint,
      );
    }
    if (continuesAfter && boxes.isNotEmpty) {
      final last = boxes.last;
      if (last.right < size.width) {
        canvas.drawRect(
          Rect.fromLTRB(last.right, last.top, size.width, last.bottom),
          paint,
        );
      }
    }
  }

  @override
  bool shouldRepaint(covariant _BlockSelectionPainter oldDelegate) {
    return oldDelegate.displaySelection != displaySelection ||
        oldDelegate.continuesAfter != continuesAfter ||
        oldDelegate.selectionColor != selectionColor ||
        oldDelegate.textSpan != textSpan;
  }
}

class _BlockCaretPainter extends CustomPainter {
  _BlockCaretPainter({
    required this.textSpan,
    required this.displayCaretOffset,
    required this.showCaret,
    required this.caretColor,
    required this.textDirection,
  });

  final TextSpan textSpan;
  final int? displayCaretOffset;
  final bool showCaret;
  final Color caretColor;
  final TextDirection textDirection;

  @override
  void paint(Canvas canvas, Size size) {
    if (!showCaret || displayCaretOffset == null) {
      return;
    }
    final painter = TextPainter(text: textSpan, textDirection: textDirection)
      ..layout(maxWidth: size.width);
    final pos = TextPosition(offset: displayCaretOffset!);
    final offset = painter.getOffsetForCaret(pos, Rect.zero);
    final height = painter.getFullHeightForCaret(pos, Rect.zero);
    final paint = Paint()
      ..color = caretColor
      ..style = PaintingStyle.fill;
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromLTWH(offset.dx, offset.dy + 1, 1.8, (height - 2).clamp(14, 40)),
        const Radius.circular(1),
      ),
      paint,
    );
  }

  @override
  bool shouldRepaint(covariant _BlockCaretPainter oldDelegate) {
    return oldDelegate.showCaret != showCaret ||
        oldDelegate.displayCaretOffset != displayCaretOffset ||
        oldDelegate.caretColor != caretColor ||
        oldDelegate.textSpan != textSpan;
  }
}

class _KbCalloutBlockWidget extends StatelessWidget {
  const _KbCalloutBlockWidget({
    required this.block,
    required this.projection,
    required this.controller,
    required this.registry,
    required this.colors,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
  });

  final BlockNode block;
  final BlockProjection projection;
  final KbEditorController controller;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;

  @override
  Widget build(BuildContext context) {
    final type = (block.metadata.calloutType ?? 'note').toLowerCase();
    final collapsed = controller.isCalloutCollapsed(block.id);
    final accent = switch (type) {
      'warning' || 'caution' => colors.warning,
      'danger' || 'error' || 'bug' => colors.danger,
      'tip' || 'success' => colors.success,
      _ => colors.focusBorder,
    };
    final tint = switch (type) {
      'warning' || 'caution' => colors.warningTint,
      'danger' || 'error' || 'bug' => colors.dangerTint,
      'tip' || 'success' => colors.successTint,
      _ => colors.field,
    };
    final icon = switch (type) {
      'warning' || 'caution' => Icons.warning_amber_rounded,
      'danger' || 'error' || 'bug' => Icons.error_outline_rounded,
      'tip' || 'success' => Icons.lightbulb_outline_rounded,
      _ => Icons.info_outline_rounded,
    };

    return Container(
      decoration: BoxDecoration(
        color: tint,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(9.5),
        child: Container(
          decoration: BoxDecoration(
            border: Border(left: BorderSide(color: accent, width: 3)),
          ),
          padding: const EdgeInsets.fromLTRB(12, 10, 12, 10),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              GestureDetector(
                key: ValueKey<String>('kb-callout-toggle-${block.id}'),
                behavior: HitTestBehavior.opaque,
                onTap: () => controller.toggleCalloutCollapsed(block.id),
                child: Row(
                  children: <Widget>[
                    Icon(icon, size: 16, color: accent),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        block.metadata.calloutTitle ?? type.toUpperCase(),
                        style: TextStyle(
                          fontSize: 13.5,
                          fontWeight: FontWeight.w600,
                          color: colors.textPrimary,
                        ),
                      ),
                    ),
                    Icon(
                      collapsed
                          ? Icons.chevron_right_rounded
                          : Icons.expand_more_rounded,
                      size: 18,
                      color: colors.textMuted,
                    ),
                  ],
                ),
              ),
              if (!collapsed) ...<Widget>[
                const SizedBox(height: 6),
                _KbTextBlockWidget(
                  block: block,
                  projection: projection,
                  controller: controller,
                  registry: registry,
                  colors: colors,
                  activeSelection: activeSelection,
                  caretOffset: caretOffset,
                  continuesAfter: continuesAfter,
                  isEditorFocused: isEditorFocused,
                  caretVisible: caretVisible,
                  composingRange: composingRange,
                  onTapPosition: onTapPosition,
                  onLongPressPosition: onLongPressPosition,
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _KbTableBlockWidget extends StatelessWidget {
  const _KbTableBlockWidget({
    required this.block,
    required this.projection,
    required this.controller,
    required this.registry,
    required this.colors,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
    required this.onEditTableCell,
  });

  final BlockNode block;
  final BlockProjection projection;
  final KbEditorController controller;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;
  final TableCellEditCallback onEditTableCell;

  @override
  Widget build(BuildContext context) {
    final showSource = controller.isTableInSourceMode(block.id);
    final rows = block.metadata.tableRows;
    final alignments = block.metadata.tableAlignments;
    final colCount = rows.fold<int>(
      alignments.length,
      (acc, r) => r.length > acc ? r.length : acc,
    );

    return Container(
      decoration: BoxDecoration(
        color: colors.canvas,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            decoration: BoxDecoration(
              color: colors.field,
              borderRadius: const BorderRadius.vertical(
                top: Radius.circular(9.5),
              ),
              border: Border(
                bottom: BorderSide(color: colors.hairline, width: 0.5),
              ),
            ),
            child: Row(
              children: <Widget>[
                Icon(Icons.table_chart_outlined, size: 14, color: colors.textMuted),
                const SizedBox(width: 6),
                Text(
                  'GFM 表格 · ${rows.length}×$colCount',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w500,
                    color: colors.textSecondary,
                  ),
                ),
                const Spacer(),
                GestureDetector(
                  key: ValueKey<String>('kb-table-toggle-${block.id}'),
                  behavior: HitTestBehavior.opaque,
                  onTap: () => controller.toggleTableSourceMode(block.id),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    child: Text(
                      showSource ? '表格' : '源码',
                      style: TextStyle(
                        fontSize: 11.5,
                        fontWeight: FontWeight.w500,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
          if (showSource)
            Padding(
              padding: const EdgeInsets.all(10),
              child: _KbTextBlockWidget(
                block: block,
                projection: projection,
                controller: controller,
                registry: registry,
                colors: colors,
                activeSelection: activeSelection,
                caretOffset: caretOffset,
                continuesAfter: continuesAfter,
                isEditorFocused: isEditorFocused,
                caretVisible: caretVisible,
                composingRange: composingRange,
                onTapPosition: onTapPosition,
                onLongPressPosition: onLongPressPosition,
              ),
            )
          else
            SingleChildScrollView(
              key: ValueKey<String>('kb-table-scroll-${block.id}'),
              scrollDirection: Axis.horizontal,
              child: Table(
                defaultColumnWidth: const IntrinsicColumnWidth(),
                border: TableBorder.symmetric(
                  inside: BorderSide(color: colors.hairline, width: 0.5),
                ),
                children: <TableRow>[
                  for (var r = 0; r < rows.length; r++)
                    TableRow(
                      decoration: r == 0
                          ? BoxDecoration(color: colors.codeInset)
                          : null,
                      children: <Widget>[
                        for (var c = 0; c < colCount; c++)
                          GestureDetector(
                            key: ValueKey<String>(
                              'kb-table-cell-${block.id}-$r-$c',
                            ),
                            behavior: HitTestBehavior.opaque,
                            onTap: controller.mode == ViewMode.reading
                                ? null
                                : () => onEditTableCell(
                                    block,
                                    r,
                                    c,
                                    c < rows[r].length ? rows[r][c] : '',
                                  ),
                            child: Container(
                              constraints: const BoxConstraints(minWidth: 88),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 8,
                              ),
                              alignment: _tableAlignmentFor(
                                c < alignments.length
                                    ? alignments[c]
                                    : TableAlign.none,
                              ),
                              child: Text(
                                c < rows[r].length ? rows[r][c] : '',
                                style: TextStyle(
                                  fontSize: 13.5,
                                  fontWeight: r == 0
                                      ? FontWeight.w600
                                      : FontWeight.w400,
                                  color: r == 0
                                      ? colors.textPrimary
                                      : colors.textBody,
                                ),
                              ),
                            ),
                          ),
                      ],
                    ),
                ],
              ),
            ),
        ],
      ),
    );
  }

  Alignment _tableAlignmentFor(TableAlign align) {
    return switch (align) {
      TableAlign.center => Alignment.center,
      TableAlign.right => Alignment.centerRight,
      TableAlign.left || TableAlign.none => Alignment.centerLeft,
    };
  }
}

class _KbEmbedBlockWidget extends StatelessWidget {
  const _KbEmbedBlockWidget({
    required this.block,
    required this.projection,
    required this.controller,
    required this.registry,
    required this.colors,
    required this.isBlockActive,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
    this.embedImageBuilder,
    this.onOpenEmbedNote,
  });

  final BlockNode block;
  final BlockProjection projection;
  final KbEditorController controller;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final bool isBlockActive;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;
  final EmbedImageBuilder? embedImageBuilder;
  final ValueChanged<String>? onOpenEmbedNote;

  @override
  Widget build(BuildContext context) {
    final target = block.metadata.embedTarget ?? block.source;
    final isImage = block.metadata.isImageEmbed;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isBlockActive)
          Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: _KbTextBlockWidget(
              block: block,
              projection: projection,
              controller: controller,
              registry: registry,
              colors: colors,
              activeSelection: activeSelection,
              caretOffset: caretOffset,
              continuesAfter: continuesAfter,
              isEditorFocused: isEditorFocused,
              caretVisible: caretVisible,
              composingRange: composingRange,
              onTapPosition: onTapPosition,
              onLongPressPosition: onLongPressPosition,
            ),
          ),
        GestureDetector(
          key: ValueKey<String>('kb-embed-card-${block.id}'),
          behavior: HitTestBehavior.opaque,
          onTap: () => onTapPosition(
            block,
            DocPos(blockId: block.id, utf16Offset: block.source.length),
            null,
          ),
          child: Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: colors.field,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(
                color: isBlockActive ? colors.focusBorder : colors.hairline,
                width: isBlockActive ? 1 : 0.5,
              ),
            ),
            child: isImage
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      if (embedImageBuilder != null)
                        embedImageBuilder!(context, target)
                      else
                        Container(
                          height: 112,
                          decoration: BoxDecoration(
                            color: colors.codeInset,
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(
                              color: colors.hairline,
                              width: 0.5,
                            ),
                          ),
                          alignment: Alignment.center,
                          child: Column(
                            mainAxisAlignment: MainAxisAlignment.center,
                            children: <Widget>[
                              Icon(
                                Icons.image_outlined,
                                size: 26,
                                color: colors.textMuted,
                              ),
                              const SizedBox(height: 6),
                              Text(
                                target,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                  fontSize: 12,
                                  color: colors.textSecondary,
                                ),
                              ),
                            ],
                          ),
                        ),
                      const SizedBox(height: 6),
                      Text(
                        '图片资源嵌入 · 点击编辑源码',
                        style: TextStyle(fontSize: 11.5, color: colors.textMuted),
                      ),
                    ],
                  )
                : Row(
                    children: <Widget>[
                      Icon(
                        Icons.description_outlined,
                        size: 18,
                        color: colors.textSecondary,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: <Widget>[
                            Text(
                              block.metadata.embedAlias ?? target,
                              style: TextStyle(
                                fontSize: 13.5,
                                fontWeight: FontWeight.w500,
                                color: colors.textPrimary,
                              ),
                            ),
                            Text(
                              '嵌入笔记 · $target',
                              style: TextStyle(
                                fontSize: 11.5,
                                color: colors.textMuted,
                              ),
                            ),
                          ],
                        ),
                      ),
                      IconButton(
                        tooltip: '打开嵌入笔记',
                        visualDensity: VisualDensity.compact,
                        onPressed: onOpenEmbedNote == null
                            ? null
                            : () => onOpenEmbedNote!(target),
                        icon: Icon(
                          Icons.open_in_new_rounded,
                          size: 16,
                          color: colors.textMuted,
                        ),
                      ),
                    ],
                  ),
          ),
        ),
      ],
    );
  }
}

class _KbCodeFenceBlockWidget extends StatelessWidget {
  const _KbCodeFenceBlockWidget({
    required this.block,
    required this.projection,
    required this.registry,
    required this.colors,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
  });

  final BlockNode block;
  final BlockProjection projection;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;

  @override
  Widget build(BuildContext context) {
    final lang = block.metadata.codeLang.isEmpty
        ? 'plain'
        : block.metadata.codeLang;
    final closedSuffix = block.metadata.fenceClosed ? '' : ' · 未闭合';
    return Container(
      decoration: BoxDecoration(
        color: colors.codeInset,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            '$lang$closedSuffix',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w500,
              color: colors.textMuted,
            ),
          ),
          const SizedBox(height: 4),
          _KbTextBlockWidget(
            block: block,
            projection: projection,
            controller: null,
            registry: registry,
            colors: colors,
            activeSelection: activeSelection,
            caretOffset: caretOffset,
            continuesAfter: continuesAfter,
            isEditorFocused: isEditorFocused,
            caretVisible: caretVisible,
            composingRange: composingRange,
            onTapPosition: onTapPosition,
            onLongPressPosition: onLongPressPosition,
            showTaskCheckboxControl: false,
          ),
        ],
      ),
    );
  }
}

class _KbMathBlockWidget extends StatelessWidget {
  const _KbMathBlockWidget({
    required this.block,
    required this.projection,
    required this.registry,
    required this.colors,
    required this.isBlockActive,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
  });

  final BlockNode block;
  final BlockProjection projection;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final bool isBlockActive;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;

  @override
  Widget build(BuildContext context) {
    final formula = block.source
        .replaceFirst(RegExp(r'^\s*\$\$\s*'), '')
        .replaceFirst(RegExp(r'\s*\$\$\s*$'), '')
        .trim();

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isBlockActive)
          Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: Container(
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                color: colors.codeInset,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: colors.focusBorder, width: 0.8),
              ),
              child: _KbTextBlockWidget(
                block: block,
                projection: projection,
                controller: null,
                registry: registry,
                colors: colors,
                activeSelection: activeSelection,
                caretOffset: caretOffset,
                continuesAfter: continuesAfter,
                isEditorFocused: isEditorFocused,
                caretVisible: caretVisible,
                composingRange: composingRange,
                onTapPosition: onTapPosition,
                onLongPressPosition: onLongPressPosition,
                showTaskCheckboxControl: false,
              ),
            ),
          ),
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () => onTapPosition(
            block,
            DocPos(blockId: block.id, utf16Offset: block.source.length),
            null,
          ),
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
            decoration: BoxDecoration(
              color: colors.field,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: colors.hairline, width: 0.5),
            ),
            child: Column(
              children: <Widget>[
                Text(
                  formula.isEmpty ? r'$$' : formula,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 14.5,
                    fontStyle: FontStyle.italic,
                    color: colors.textPrimary,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  'LaTeX 块级公式 · 原生预览',
                  style: TextStyle(fontSize: 11, color: colors.textMuted),
                ),
              ],
            ),
          ),
        ),
      ],
    );
  }
}

class _KbMermaidBlockWidget extends StatelessWidget {
  const _KbMermaidBlockWidget({
    required this.block,
    required this.projection,
    required this.registry,
    required this.colors,
    required this.isBlockActive,
    required this.activeSelection,
    required this.caretOffset,
    required this.continuesAfter,
    required this.isEditorFocused,
    required this.caretVisible,
    required this.composingRange,
    required this.onTapPosition,
    required this.onLongPressPosition,
  });

  final BlockNode block;
  final BlockProjection projection;
  final BlockLayoutRegistry registry;
  final PigcodeColors colors;
  final bool isBlockActive;
  final SourceRange? activeSelection;
  final int? caretOffset;
  final bool continuesAfter;
  final bool isEditorFocused;
  final bool caretVisible;
  final TextRange? composingRange;
  final BlockTapCallback onTapPosition;
  final void Function(BlockNode block, DocPos pos) onLongPressPosition;

  @override
  Widget build(BuildContext context) {
    final edges = _extractMermaidEdges(block.source);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isBlockActive)
          Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: Container(
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                color: colors.codeInset,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: colors.focusBorder, width: 0.8),
              ),
              child: _KbTextBlockWidget(
                block: block,
                projection: projection,
                controller: null,
                registry: registry,
                colors: colors,
                activeSelection: activeSelection,
                caretOffset: caretOffset,
                continuesAfter: continuesAfter,
                isEditorFocused: isEditorFocused,
                caretVisible: caretVisible,
                composingRange: composingRange,
                onTapPosition: onTapPosition,
                onLongPressPosition: onLongPressPosition,
                showTaskCheckboxControl: false,
              ),
            ),
          ),
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () => onTapPosition(
            block,
            DocPos(blockId: block.id, utf16Offset: block.source.length),
            null,
          ),
          child: Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: colors.field,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: colors.hairline, width: 0.5),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.account_tree_outlined,
                      size: 14,
                      color: colors.textSecondary,
                    ),
                    const SizedBox(width: 6),
                    Text(
                      'Mermaid 流程图 · 零 WebView 原生预览',
                      style: TextStyle(
                        fontSize: 11.5,
                        fontWeight: FontWeight.w500,
                        color: colors.textSecondary,
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                if (edges.isEmpty)
                  Text(
                    block.source,
                    maxLines: 3,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 12,
                      color: colors.textMuted,
                    ),
                  )
                else
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    children: <Widget>[
                      for (final edge in edges)
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 8,
                            vertical: 4,
                          ),
                          decoration: BoxDecoration(
                            color: colors.elevated,
                            borderRadius: BorderRadius.circular(6),
                            border: Border.all(
                              color: colors.controlBorder,
                              width: 0.5,
                            ),
                          ),
                          child: Text(
                            '${edge.$1} → ${edge.$2}',
                            style: TextStyle(
                              fontSize: 12,
                              color: colors.textPrimary,
                            ),
                          ),
                        ),
                    ],
                  ),
              ],
            ),
          ),
        ),
      ],
    );
  }

  List<(String, String)> _extractMermaidEdges(String source) {
    final edges = <(String, String)>[];
    final edgeRegex = RegExp(r'([A-Za-z0-9_\u4e00-\u9fff]+)\s*[-=.]+>\s*([A-Za-z0-9_\u4e00-\u9fff]+)');
    for (final m in edgeRegex.allMatches(source)) {
      edges.add((m.group(1)!, m.group(2)!));
      if (edges.length >= 6) {
        break;
      }
    }
    return edges;
  }
}

class _KbThematicBreakWidget extends StatelessWidget {
  const _KbThematicBreakWidget({
    required this.block,
    required this.colors,
    required this.isSelected,
    required this.onTap,
  });

  final BlockNode block;
  final PigcodeColors colors;
  final bool isSelected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onTap,
      child: Container(
        color: isSelected ? colors.selectionHighlight : Colors.transparent,
        padding: const EdgeInsets.symmetric(vertical: 10),
        child: const PigcodeHairline(),
      ),
    );
  }
}
