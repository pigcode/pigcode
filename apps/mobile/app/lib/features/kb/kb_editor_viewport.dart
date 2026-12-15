import 'package:flutter/material.dart';

import '../../app/theme.dart';
import '../kb_poc/block_layout_registry.dart';
import '../kb_poc/block_sliver.dart';
import '../kb_poc/document_model.dart';
import '../kb_poc/editor_controller.dart';

/// Store a block and the position of its top edge, since the estimated extent
/// of a distant sliver changes as variable-height blocks are measured.
typedef KbReadingSpot = ({
  DocumentBuffer document,
  ScrollAnchorSnapshot? anchor,
  double offset,
});

class KbEditorViewport {
  KbEditorViewport(
    this.editor,
    this.registry,
    this.scroll,
    this.viewportKey,
    this.blocksKey,
    this.focus,
  );
  final KbEditorController editor;
  final BlockLayoutRegistry registry;
  final ScrollController scroll;
  final GlobalKey viewportKey;
  final GlobalKey blocksKey;
  final FocusNode focus;
  bool _pendingCaret = false;
  final back = ValueNotifier<KbReadingSpot?>(null);
  // The tab owns the lifetime of this tiny bookmark. No Markdown or editor
  // tree is held after popping the phone route. Different hosts and reopened
  // tabs never share a session, even when the relative paths match.
  static final _places =
      Expando<
        ({int count, int index, int signature, double dy, double offset})
      >();
  Object? _session;

  void leave() {
    final token = _session;
    if (token == null) return;
    _session = null;
    final spot = capture();
    final anchor = spot?.anchor;
    if (spot == null || anchor == null || spot.offset <= 0) {
      _places[token] = null;
      return;
    }
    _places[token] = (
      count: spot.document.blockCount,
      index: anchor.blockIndex,
      signature: spot.document.blockAt(anchor.blockIndex).source.hashCode,
      dy: anchor.offsetFromViewportTop,
      offset: spot.offset,
    );
  }

  void enter(Object token, {required bool restorePosition}) {
    if (identical(_session, token)) return;
    _session = token;
    final place = _places[token];
    final doc = editor.document;
    if (!restorePosition || place == null || doc.blockCount != place.count) {
      return;
    }
    final block = doc.blockAt(place.index);
    if (block.source.hashCode != place.signature) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!identical(_session, token) || doc != editor.document) return;
      restore((
        document: doc,
        offset: place.offset,
        anchor: ScrollAnchorSnapshot(
          blockId: block.id,
          blockIndex: place.index,
          offsetFromViewportTop: place.dy,
        ),
      ));
    });
  }

  void dispose() => back.dispose();

  RenderBox? get _box {
    final obj = viewportKey.currentContext?.findRenderObject();
    return obj is RenderBox && obj.attached && obj.hasSize ? obj : null;
  }

  KbReadingSpot? capture() {
    final view = _box;
    if (view == null || !scroll.hasClients) return null;
    final doc = editor.document;
    return (
      document: doc,
      anchor: registry.captureScrollAnchor(view, doc),
      offset: scroll.offset,
    );
  }

  int currentSection(KbReadingSpot? spot) {
    final doc = editor.document;
    final view = _box;
    final heading = view == null ? null : registry.headingNearTop(view, doc);
    if (heading != null) return heading;
    var block = spot?.anchor?.blockIndex ?? 0;
    while (block > 0 && doc.blockAt(block).kind != BlockKind.heading) {
      block--;
    }
    return block;
  }

  void remember(KbReadingSpot? start, int targetIndex) {
    final view = _box;
    if (start == null ||
        view == null ||
        start.document != editor.document ||
        targetIndex < 0 ||
        targetIndex >= editor.blockCount) {
      return;
    }
    final target = editor.document.blockAt(targetIndex);
    final rect = registry.handleFor(target.id)?.globalBlockRect();
    final top = view.localToGlobal(Offset.zero).dy;
    if (rect == null ||
        rect.top < top ||
        rect.bottom > top + view.size.height) {
      back.value = start;
    }
  }

  /// A paragraph (or code fence) may span many screens. Align to the
  /// actual matching line. A match already in view should leave it still.
  bool revealMatch(int blockId, int sourceOffset) {
    final view = _box;
    if (view == null || !scroll.hasClients) return false;
    final hit = registry
        .handleFor(blockId)
        ?.caretGeometryForSource(sourceOffset);
    if (hit == null) return false;
    final top = hit.globalTopLeft.dy - view.localToGlobal(Offset.zero).dy;
    if (top < 4 || top + hit.lineHeight > view.size.height - 4) {
      _move(scroll.offset + top - view.size.height * .22);
    }
    return true;
  }

  void _move(double offset) {
    final position = scroll.position;
    final goal = offset.clamp(
      position.minScrollExtent,
      position.maxScrollExtent,
    );
    if ((position.pixels - goal).abs() > 0.5) scroll.jumpTo(goal);
  }

  void restore(KbReadingSpot spot, {bool retry = true}) {
    final box = _box;
    if (box == null || !scroll.hasClients || spot.document != editor.document) {
      return;
    }
    final anchor = spot.anchor;
    if (spot.offset <= 0 || anchor == null) {
      _move(spot.offset);
      return;
    }
    final rect = registry.handleFor(anchor.blockId)?.globalBlockRect();
    if (rect != null) {
      final dy =
          rect.top -
          box.localToGlobal(Offset.zero).dy -
          anchor.offsetFromViewportTop;
      _move(scroll.offset + dy);
      return;
    }
    if (!retry) return;
    final index = editor.document.indexOfBlock(anchor.blockId);
    if (!KbBlockSliver.seek(blocksKey, index, scroll)) _move(spot.offset);
    WidgetsBinding.instance.addPostFrameCallback(
      (_) => restore(spot, retry: false),
    );
  }

  /// Only editor input and a changing keyboard schedule this. A blink or a
  /// manual scroll must never drag a reader back to the insertion point.
  void revealCaret({bool retry = true}) {
    if (_pendingCaret ||
        !focus.hasPrimaryFocus ||
        !editor.selection.isCollapsed) {
      return;
    }
    _pendingCaret = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _pendingCaret = false;
      final view = _box;
      if (view == null ||
          !focus.hasPrimaryFocus ||
          !scroll.hasClients ||
          !editor.selection.isCollapsed ||
          editor.mode == ViewMode.reading) {
        return;
      }
      final pos = editor.selection.focus;
      final caret = registry
          .handleFor(pos.blockId)
          ?.caretGeometryForSource(pos.utf16Offset);
      if (caret == null) {
        final index = editor.document.indexOfBlock(pos.blockId);
        if (retry && index >= 0) {
          if (!KbBlockSliver.seek(blocksKey, index, scroll)) {
            _move(scroll.position.maxScrollExtent * index / editor.blockCount);
          }
          revealCaret(retry: false);
        }
        return;
      }
      final top = view.localToGlobal(Offset.zero).dy;
      // Keep one line of context below the insertion point when possible.
      final pad = ((view.size.height - caret.lineHeight) / 2).clamp(
        0.0,
        caret.lineHeight + 12,
      );
      final below = caret.globalBottom.dy - (top + view.size.height - pad);
      final above = caret.globalTopLeft.dy - (top + pad);
      if (below > 0) {
        _move(scroll.offset + below);
      } else if (above < 0) {
        _move(scroll.offset + above);
      }
    });
  }
}

class KbReturnToPlace extends StatelessWidget {
  const KbReturnToPlace({
    super.key,
    required this.viewport,
    required this.onReturn,
  });
  final KbEditorViewport viewport;
  final VoidCallback onReturn;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return ValueListenableBuilder(
      valueListenable: viewport.back,
      builder: (context, place, _) {
        if (place == null) return const SizedBox.shrink();
        return SafeArea(
          top: false,
          child: Material(
            color: colors.canvas,
            shadowColor: Colors.black.withValues(alpha: 0.22),
            elevation: 4,
            shape: StadiumBorder(side: BorderSide(color: colors.hairline)),
            clipBehavior: Clip.antiAlias,
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                TextButton.icon(
                  key: const ValueKey('kb-return-to-place'),
                  style: TextButton.styleFrom(
                    foregroundColor: colors.textPrimary,
                    padding: const EdgeInsets.fromLTRB(14, 0, 10, 0),
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    minimumSize: const Size(0, 40),
                  ),
                  icon: const Icon(Icons.keyboard_return_rounded, size: 17),
                  label: const Text(
                    '回到原处',
                    style: TextStyle(
                      fontSize: 13.5,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                  onPressed: onReturn,
                ),
                SizedBox(
                  height: 16,
                  child: VerticalDivider(width: 1, color: colors.hairline),
                ),
                IconButton(
                  key: const ValueKey('kb-return-dismiss'),
                  icon: Icon(
                    Icons.close_rounded,
                    size: 16,
                    color: colors.textSecondary,
                  ),
                  tooltip: '收起返回提示',
                  style: IconButton.styleFrom(
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    minimumSize: const Size(38, 40),
                  ),
                  onPressed: () => viewport.back.value = null,
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}
