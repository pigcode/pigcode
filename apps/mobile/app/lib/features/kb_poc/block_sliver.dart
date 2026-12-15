import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

import 'document_model.dart';
import 'editor_controller.dart';

/// Only the controls outside the document depend on these values. A text
/// delta or caret blink should never rebuild the route or the sliver list.
typedef KbEditorControls = (
  DocumentBuffer,
  ViewMode,
  CompletionSession?,
  LinkActionPrompt?,
  bool,
);

extension KbEditorControlState on KbEditorController {
  KbEditorControls get controls =>
      (document, mode, completion, linkPrompt, selection.isCollapsed);
}

/// Keep one clock per focused editor. During a burst the caret stays lit
/// and no new timers are scheduled by individual keystrokes.
class KbCaretBlink extends ValueNotifier<bool> {
  KbCaretBlink() : super(false);
  Timer? _timer;
  bool _typing = false;

  void start() {
    value = true;
    _timer ??= Timer.periodic(const Duration(milliseconds: 540), (_) {
      if (!_typing) value = !value;
      _typing = false;
    });
  }

  void touch() {
    if (_timer == null) return;
    _typing = true;
    value = true;
  }

  void stop() {
    _timer?.cancel();
    _timer = null;
    _typing = false;
    value = false;
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }
}

typedef KbVisibleBlockBuilder =
    Widget Function(BuildContext, BlockNode, ValueListenable<bool>);

/// The sliver tracks structure. Each mounted slot observes its own block,
/// including selection transitions and editor-only state not stored in Markdown.
class KbBlockSliver extends StatefulWidget {
  const KbBlockSliver({
    super.key,
    required this.controller,
    required this.caretVisible,
    required this.builder,
  });
  final KbEditorController controller;
  final ValueListenable<bool> caretVisible;
  final KbVisibleBlockBuilder builder;

  static bool seek(GlobalKey key, int index, ScrollController scroll) {
    final render = key.currentContext?.findRenderObject();
    return render is _SeekableRenderList && render.seek(index, scroll);
  }

  @override
  State<KbBlockSliver> createState() => _KbBlockSliverState();
}

class _KbBlockSliverState extends State<KbBlockSliver> {
  late int _count;
  @override
  void initState() {
    super.initState();
    _count = widget.controller.blockCount;
    widget.controller.addListener(_onStructure);
  }

  @override
  void didUpdateWidget(KbBlockSliver oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.controller != widget.controller) {
      oldWidget.controller.removeListener(_onStructure);
      widget.controller.addListener(_onStructure);
    }
    _count = widget.controller.blockCount;
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onStructure);
    super.dispose();
  }

  void _onStructure() {
    final count = widget.controller.blockCount;
    if (_count != count) setState(() => _count = count);
  }

  @override
  Widget build(BuildContext context) => _SeekableList(
    count: _count,
    builder: (context, index) => _Slot(index: index, owner: widget),
  );
}

class _Slot extends StatefulWidget {
  const _Slot({required this.index, required this.owner});
  final int index;
  final KbBlockSliver owner;
  @override
  State<_Slot> createState() => _SlotState();
}

typedef _PaintState = (
  BlockNode,
  ViewMode,
  DocSelection?,
  TextRange?,
  bool,
  bool,
);

class _SlotState extends State<_Slot> {
  _PaintState? _painted;
  _PaintState? _state() {
    final owner = widget.owner;
    final ctrl = owner.controller;
    if (widget.index >= ctrl.blockCount) return null;
    final block = ctrl.document.blockAt(widget.index);
    final sel = ctrl.selection;
    final selected = sel.isCollapsed
        ? sel.focus.blockId == block.id
        : ctrl.document.selectionRangeInBlock(block.id) != null;
    return (
      block,
      ctrl.mode,
      selected ? sel : null,
      ctrl.composingRangeForBlock(block.id),
      ctrl.isCalloutCollapsed(block.id),
      ctrl.isTableInSourceMode(block.id),
    );
  }

  @override
  void initState() {
    super.initState();
    widget.owner.controller.addListener(_edit);
  }

  @override
  void didUpdateWidget(_Slot oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.owner.controller != widget.owner.controller) {
      oldWidget.owner.controller.removeListener(_edit);
      widget.owner.controller.addListener(_edit);
    }
  }

  @override
  void dispose() {
    widget.owner.controller.removeListener(_edit);
    super.dispose();
  }

  void _edit() {
    if (_state() != _painted) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final current = _painted = _state();
    if (current == null) return const SizedBox.shrink();
    return widget.owner.builder(context, current.$1, widget.owner.caretVisible);
  }
}

/// RenderSliverList normally fills a gap by walking every intermediate row.
/// For a discontinuous jump in a long document, mount at the destination
/// first and let the stock sliver measure real, variable-height neighbours.
/// Normal scrolling, gestures, scroll anchoring and short lists remain native.
class _SeekableList extends SliverList {
  _SeekableList({required int count, required IndexedWidgetBuilder builder})
    : super(delegate: SliverChildBuilderDelegate(builder, childCount: count));
  @override
  RenderSliverList createRenderObject(BuildContext context) =>
      _SeekableRenderList(
        childManager: context as SliverMultiBoxAdaptorElement,
      );
}

class _SeekableRenderList extends RenderSliverList {
  _SeekableRenderList({required super.childManager});

  int? _requested;
  static const _threshold = 96;

  bool seek(int index, ScrollController scroll) {
    final count = childManager.estimatedChildCount ?? 0;
    final extent = geometry?.scrollExtent ?? 0;
    if (count < _threshold ||
        index < 0 ||
        index >= count ||
        extent <= 0 ||
        !extent.isFinite ||
        !scroll.hasClients) {
      return false;
    }
    final target = constraints.precedingScrollExtent + extent * index / count;
    _requested = index;
    markNeedsLayout();
    scroll.jumpTo(
      target.clamp(
        scroll.position.minScrollExtent,
        scroll.position.maxScrollExtent,
      ),
    );
    return true;
  }

  @override
  void performLayout() {
    final request = _requested;
    _requested = null;
    final count = childManager.estimatedChildCount ?? 0;
    final extent = geometry?.scrollExtent ?? 0;
    if (count >= _threshold && extent.isFinite && extent > 0) {
      final start = constraints.scrollOffset + constraints.cacheOrigin;
      final first = firstChild;
      final last = lastChild;
      final distance = constraints.viewportMainAxisExtent * 3;
      final low = first == null ? 0.0 : childScrollOffset(first) ?? 0.0;
      final high = last == null ? 0.0 : childScrollOffset(last) ?? low;
      final far = start > high + distance || start + distance < low;
      if (far || request != null) {
        final average = extent / count;
        var index = request ?? (start / average).floor();
        if (request == null &&
            constraints.scrollOffset + constraints.remainingPaintExtent >=
                extent - 1) {
          index = count - 1;
        }
        index = index.clamp(0, count - 1);
        if (first != null) collectGarbage(childCount, 0);
        addInitialChild(index: index, layoutOffset: index * average);
      }
    }
    super.performLayout();
  }
}
