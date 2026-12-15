import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

import '../../app/theme.dart';
import 'projection.dart';

/// A projected Markdown paragraph contains styled text, never inline widgets.
/// Text, search, selection, hit testing and the caret all use a single layout.
class BlockParagraph extends LeafRenderObjectWidget {
  const BlockParagraph({
    super.key,
    required this.display,
    required this.compactBlank,
    required this.colors,
    required this.caret,
    required this.blink,
    required this.selection,
    required this.continuesAfter,
    required this.hits,
    required this.activeHit,
    required this.headingLevel,
    required this.onTapAt,
    required this.onLongPressAt,
    required this.onTap,
    required this.onLongPress,
  });
  final DisplayProjection display;
  final bool compactBlank;
  final PigcodeColors colors;
  final int? caret;
  final ValueListenable<bool> blink;
  final TextRange? selection;
  final bool continuesAfter;
  final List<TextRange> hits;
  final TextRange? activeHit;
  final int headingLevel;
  final ValueChanged<Offset> onTapAt, onLongPressAt;
  final VoidCallback onTap, onLongPress;

  @override
  RenderBlockParagraph createRenderObject(BuildContext context) =>
      RenderBlockParagraph(
        this,
        Directionality.of(context),
        Localizations.maybeLocaleOf(context),
        MediaQuery.textScalerOf(context),
      );
  @override
  void updateRenderObject(
    BuildContext context,
    RenderBlockParagraph renderObject,
  ) {
    renderObject.update(
      this,
      Directionality.of(context),
      Localizations.maybeLocaleOf(context),
      MediaQuery.textScalerOf(context),
    );
  }
}

class RenderBlockParagraph extends RenderBox
    with RelayoutWhenSystemFontsChangeMixin {
  RenderBlockParagraph(
    this._data,
    TextDirection direction,
    Locale? locale,
    TextScaler scale,
  ) : _painter = TextPainter(
        text: _data.display.textSpan,
        textDirection: direction,
        locale: locale,
        textScaler: scale,
      );
  final TextPainter _painter;
  BlockParagraph _data;
  BoxConstraints? _measured;
  Size? _extent;

  ValueListenable<bool>? _listening;
  void _listen(ValueListenable<bool>? blink) {
    if (identical(_listening, blink)) return;
    _listening?.removeListener(markNeedsPaint);
    _listening = blink;
    blink?.addListener(markNeedsPaint);
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    if (_data.caret != null) _listen(_data.blink);
  }

  @override
  void detach() {
    _listen(null);
    super.detach();
  }

  void update(
    BlockParagraph next,
    TextDirection direction,
    Locale? locale,
    TextScaler scale,
  ) {
    final previous = _data;
    _data = next;
    if (attached) _listen(next.caret == null ? null : next.blink);
    final changed = previous.display.displayText != next.display.displayText;
    if (changed ||
        _painter.textDirection != direction ||
        previous.headingLevel != next.headingLevel ||
        previous.onTap != next.onTap ||
        previous.onLongPress != next.onLongPress) {
      markNeedsSemanticsUpdate();
    }
    if (changed ||
        previous.compactBlank != next.compactBlank ||
        _painter.text != next.display.textSpan ||
        _painter.textDirection != direction ||
        _painter.locale != locale ||
        _painter.textScaler != scale) {
      _painter
        ..text = next.display.textSpan
        ..textDirection = direction
        ..locale = locale
        ..textScaler = scale;
      // Only a real size change needs to invalidate the variable-height list.
      // The same layout is reused when the parent subsequently measures us.
      final bounds = _measured;
      if (bounds == null || _measure(_painter, bounds) != _extent) {
        markNeedsLayout();
        return;
      }
    }
    markNeedsPaint();
  }

  @override
  void systemFontsDidChange() {
    _painter.markNeedsLayout();
    super.systemFontsDidChange();
  }

  @override
  void dispose() {
    _tap?.dispose();
    _longPress?.dispose();
    _painter.dispose();
    super.dispose();
  }

  Size _measure(TextPainter painter, BoxConstraints bounds) {
    // A Markdown paragraph break is a real, tappable line. It has no
    // glyphs, and must still fit an insertion caret at larger font sizes.
    if (_data.compactBlank) {
      return bounds.constrain(
        Size(
          bounds.hasBoundedWidth ? bounds.maxWidth : bounds.minWidth,
          painter.textScaler.scale(16).clamp(16.0, double.infinity) + 4,
        ),
      );
    }
    painter.layout(
      minWidth: bounds.hasBoundedWidth ? bounds.maxWidth : bounds.minWidth,
      maxWidth: bounds.maxWidth,
    );
    return bounds.constrain(
      Size(painter.width, painter.height < 24 ? 24 : painter.height),
    );
  }

  @override
  Size computeDryLayout(BoxConstraints constraints) {
    final measure = TextPainter(
      text: _painter.text,
      textDirection: _painter.textDirection,
      locale: _painter.locale,
      textScaler: _painter.textScaler,
    );
    try {
      return _measure(measure, constraints);
    } finally {
      measure.dispose();
    }
  }

  @override
  void performLayout() {
    _measured = constraints;
    size = _extent = _measure(_painter, constraints);
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final canvas = context.canvas;
    canvas.save();
    canvas.translate(offset.dx, offset.dy);
    for (final hit in _data.hits) {
      final range = _data.display.offsetMap.sourceRangeToDisplay(
        hit.start,
        hit.end,
      );
      if (!range.isCollapsed) {
        _highlight(
          canvas,
          range,
          _data.colors.warning.withValues(
            alpha: hit == _data.activeHit ? 0.42 : 0.19,
          ),
          false,
        );
      }
    }
    final selection = _data.selection;
    if (selection != null && !selection.isCollapsed) {
      _highlight(canvas, selection, _data.colors.selectionHighlight, true);
    }
    if (!_data.compactBlank) _painter.paint(canvas, Offset.zero);
    if (_data.caret case final caret? when _data.blink.value) {
      final pos = TextPosition(offset: caret);
      final at = getOffsetForCaret(pos, Rect.zero);
      final height = getFullHeightForCaret(pos);
      final paint = Paint()..color = _data.colors.primaryBg;
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(at.dx, at.dy + 1, 1.8, (height - 2).clamp(14, 64)),
          const Radius.circular(1),
        ),
        paint,
      );
    }
    canvas.restore();
  }

  void _highlight(
    Canvas canvas,
    TextRange range,
    Color color,
    bool isSelection,
  ) {
    final boxes = _painter.getBoxesForSelection(
      TextSelection(baseOffset: range.start, extentOffset: range.end),
    );
    final paint = Paint()..color = color;
    if (boxes.isEmpty) {
      if (isSelection) canvas.drawRect(Offset.zero & size, paint);
      return;
    }
    for (final box in boxes) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          box.toRect().inflate(isSelection ? 0 : 0.6),
          Radius.circular(isSelection ? 2 : 3),
        ),
        paint,
      );
    }
    if (isSelection && _data.continuesAfter) {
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
  void describeSemanticsConfiguration(SemanticsConfiguration config) {
    super.describeSemanticsConfiguration(config);
    config
      ..isSemanticBoundary = true
      ..onTap = _data.onTap
      ..onLongPress = _data.onLongPress
      ..textDirection = _painter.textDirection
      ..label = _data.display.displayText;
    if (_data.headingLevel > 0) {
      config
        ..isHeader = true
        ..headingLevel = _data.headingLevel;
    }
  }

  // Allocate recognizers only on interaction. Keep them alive while
  // typing in this paragraph; each keystroke only replaces display data.
  TapGestureRecognizer? _tap;
  LongPressGestureRecognizer? _longPress;

  @override
  void handleEvent(PointerEvent event, BoxHitTestEntry entry) {
    if (event is! PointerDownEvent) return;
    _tap ??= TapGestureRecognizer(debugOwner: this)
      ..onTapUp = (details) {
        if (attached) _data.onTapAt(details.globalPosition);
      };
    _longPress ??= LongPressGestureRecognizer(debugOwner: this)
      ..onLongPressStart = (details) {
        if (attached) _data.onLongPressAt(details.globalPosition);
      };
    _tap!.addPointer(event);
    _longPress!.addPointer(event);
  }

  @override
  bool hitTestSelf(Offset position) => true;
  TextPosition getPositionForOffset(Offset offset) => _data.compactBlank
      ? const TextPosition(offset: 0)
      : _painter.getPositionForOffset(offset);
  Offset getOffsetForCaret(TextPosition pos, Rect prototype) =>
      _data.compactBlank
      ? Offset.zero
      : _painter.getOffsetForCaret(pos, prototype);
  double getFullHeightForCaret(TextPosition pos) => _data.compactBlank
      ? size.height
      : _painter.getFullHeightForCaret(pos, Rect.zero);
}
