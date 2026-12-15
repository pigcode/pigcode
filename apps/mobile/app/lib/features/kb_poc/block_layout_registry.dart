import 'package:flutter/widgets.dart';

import 'block_paragraph.dart';
import 'document_model.dart';
import 'projection.dart';

/// Measured caret endpoint in global viewport coordinates.
@immutable
class CaretGeometry {
  const CaretGeometry({required this.globalTopLeft, required this.lineHeight});

  final Offset globalTopLeft;
  final double lineHeight;

  Offset get globalBottom => globalTopLeft.translate(0, lineHeight);
}

/// Snapshot of the topmost visible block used to preserve scroll anchor across
/// LivePreview / Source / Reading mode switches (LP-2: drift < 24px).
@immutable
class ScrollAnchorSnapshot {
  const ScrollAnchorSnapshot({
    required this.blockId,
    required this.blockIndex,
    required this.offsetFromViewportTop,
  });

  final int blockId;
  final int blockIndex;
  final double offsetFromViewportTop;
}

/// Layout registration for a single mounted block in the virtualized `SliverList`.
class BlockLayoutHandle {
  BlockLayoutHandle({
    required this.blockId,
    required this.blockBoxKey,
    required this.textKey,
    required this.displayProjection,
  });

  final int blockId;
  final GlobalKey blockBoxKey;
  final GlobalKey textKey;
  DisplayProjection displayProjection;

  RenderBox? get blockBox {
    final ro = blockBoxKey.currentContext?.findRenderObject();
    return ro is RenderBox && ro.attached && ro.hasSize ? ro : null;
  }

  RenderBlockParagraph? get renderParagraph {
    final ro = textKey.currentContext?.findRenderObject();
    return ro is RenderBlockParagraph && ro.attached && ro.hasSize ? ro : null;
  }

  Rect? globalBlockRect() {
    final box = blockBox;
    if (box == null) {
      return null;
    }
    final topLeft = box.localToGlobal(Offset.zero);
    return topLeft & box.size;
  }

  /// Hit-tests [globalPosition] against this block's `RenderBlockParagraph` and
  /// maps the display offset back through [OffsetMap] to exact UTF-16 source.
  DocPos hitTestGlobal(Offset globalPosition, BlockNode block) {
    final rp = renderParagraph;
    if (rp == null) {
      return DocPos(blockId: block.id, utf16Offset: block.source.length);
    }
    final local = rp.globalToLocal(globalPosition);
    final clamped = Offset(
      local.dx.clamp(0.0, rp.size.width),
      local.dy.clamp(0.0, rp.size.height),
    );
    final dispPos = rp.getPositionForOffset(clamped);
    final srcOffset = displayProjection.offsetMap.displayToSource(
      dispPos.offset,
    );
    return DocPos(
      blockId: block.id,
      utf16Offset: srcOffset.clamp(0, block.source.length),
    );
  }

  /// Computes global caret coordinates for a source UTF-16 offset.
  CaretGeometry? caretGeometryForSource(
    int srcUtf16, {
    RenderObject? ancestor,
  }) {
    final rp = renderParagraph;
    if (rp != null) {
      final disp = displayProjection.offsetMap.sourceToDisplay(srcUtf16);
      final pos = TextPosition(offset: disp);
      final localOffset = rp.getOffsetForCaret(pos, Rect.zero);
      final caretHeight = rp.getFullHeightForCaret(pos);
      return CaretGeometry(
        globalTopLeft: rp.localToGlobal(localOffset, ancestor: ancestor),
        lineHeight: caretHeight > 0 ? caretHeight : 22.0,
      );
    }
    final box = blockBox;
    if (box != null) {
      final topLeft = box.localToGlobal(Offset.zero, ancestor: ancestor);
      return CaretGeometry(
        globalTopLeft: srcUtf16 == 0
            ? topLeft
            : topLeft.translate(box.size.width, 0),
        lineHeight: box.size.height.clamp(22.0, 48.0),
      );
    }
    return null;
  }

  /// Returns a [ProjectedLink] if [srcUtf16] hits one inside this block.
  ProjectedLink? hitTestLinkAtSource(int srcUtf16) {
    for (final link in displayProjection.projection.links) {
      if (srcUtf16 >= link.range.start && srcUtf16 <= link.range.end) {
        return link;
      }
    }
    return null;
  }
}

/// Registry tracking currently mounted blocks inside the virtualized `SliverList`
/// to support sub-millisecond tap hit-testing, cross-block selection handles,
/// vertical visual-X caret preservation, and mode-switch scroll anchoring.
class BlockLayoutRegistry {
  final Map<int, BlockLayoutHandle> _handles = <int, BlockLayoutHandle>{};

  void register(BlockLayoutHandle handle) {
    _handles[handle.blockId] = handle;
  }

  void unregister(int blockId, BlockLayoutHandle handle) {
    if (identical(_handles[blockId], handle)) {
      _handles.remove(blockId);
    }
  }

  BlockLayoutHandle? handleFor(int blockId) => _handles[blockId];

  int get mountedBlockCount => _handles.length;

  /// Hit-tests a global pointer position across all currently mounted blocks,
  /// cleanly bridging inter-block vertical gaps for continuous cross-block drag.
  DocPos? hitTestDocumentGlobal(Offset globalPosition, DocumentBuffer doc) {
    if (_handles.isEmpty) {
      return null;
    }

    BlockLayoutHandle? bestHandle;
    double bestDistY = double.infinity;

    for (final handle in _handles.values) {
      final rect = handle.globalBlockRect();
      if (rect == null) {
        continue;
      }
      if (globalPosition.dy >= rect.top && globalPosition.dy <= rect.bottom) {
        final block = doc.blockById(handle.blockId);
        if (block != null) {
          return handle.hitTestGlobal(globalPosition, block);
        }
      }
      final distY = globalPosition.dy < rect.top
          ? rect.top - globalPosition.dy
          : globalPosition.dy - rect.bottom;
      if (distY < bestDistY) {
        bestDistY = distY;
        bestHandle = handle;
      }
    }

    if (bestHandle != null) {
      final block = doc.blockById(bestHandle.blockId);
      final rect = bestHandle.globalBlockRect();
      if (block != null && rect != null) {
        final clampedY = globalPosition.dy.clamp(rect.top + 2, rect.bottom - 2);
        return bestHandle.hitTestGlobal(
          Offset(globalPosition.dx, clampedY),
          block,
        );
      }
    }
    return null;
  }

  /// Resolves global caret coordinates for a [DocPos].
  CaretGeometry? caretGeometry(DocPos pos) {
    final handle = _handles[pos.blockId];
    return handle?.caretGeometryForSource(pos.utf16Offset);
  }

  /// Moves caret vertically by one line (`direction = -1` for Up, `+1` for Down),
  /// preserving [preferredVisualX] across wrapped lines and block boundaries,
  /// including rich blocks like tables/images/code fences (LP-3).
  ({DocPos pos, double visualX})? moveVertically({
    required DocPos current,
    required int direction,
    required double? preferredVisualX,
    required DocumentBuffer doc,
  }) {
    final curIdx = doc.indexOfBlock(current.blockId);
    if (curIdx < 0) {
      return null;
    }
    final curBlock = doc.blockAt(curIdx);
    final curHandle = _handles[curBlock.id];
    final curGeom = curHandle?.caretGeometryForSource(current.utf16Offset);
    final targetX = preferredVisualX ?? curGeom?.globalTopLeft.dx ?? 24.0;

    // 1. Try moving to an adjacent visual line inside the current block first.
    if (curHandle != null &&
        curGeom != null &&
        curHandle.renderParagraph != null) {
      final probeY = direction < 0
          ? curGeom.globalTopLeft.dy - curGeom.lineHeight * 0.6
          : curGeom.globalTopLeft.dy + curGeom.lineHeight * 1.4;
      final blockRect = curHandle.globalBlockRect();
      if (blockRect != null &&
          probeY >= blockRect.top &&
          probeY <= blockRect.bottom) {
        final candidate = curHandle.hitTestGlobal(
          Offset(targetX, probeY),
          curBlock,
        );
        if (candidate != current) {
          return (pos: candidate, visualX: targetX);
        }
      }
    }

    // 2. Cross block boundary into previous or next block while preserving targetX.
    final nextIdx = curIdx + (direction < 0 ? -1 : 1);
    if (nextIdx < 0 || nextIdx >= doc.blockCount) {
      return null;
    }
    final nextBlock = doc.blockAt(nextIdx);
    final nextHandle = _handles[nextBlock.id];
    if (nextHandle != null) {
      final rect = nextHandle.globalBlockRect();
      if (rect != null && nextHandle.renderParagraph != null) {
        final probeY = direction < 0 ? rect.bottom - 6.0 : rect.top + 6.0;
        final pos = nextHandle.hitTestGlobal(
          Offset(targetX, probeY),
          nextBlock,
        );
        return (pos: pos, visualX: targetX);
      }
    }

    // Fallback for unmounted or non-textual rich blocks: land cleanly at start/end
    // while keeping preferredVisualX intact for the next step!
    return (
      pos: DocPos(
        blockId: nextBlock.id,
        utf16Offset: direction < 0 ? nextBlock.source.length : 0,
      ),
      visualX: targetX,
    );
  }

  /// A jump intentionally leaves some context above the destination.
  /// Prefer a heading near the top over text left from the previous section.
  int? headingNearTop(RenderBox viewport, DocumentBuffer doc) {
    final top = viewport.localToGlobal(Offset.zero).dy;
    var limit = top + viewport.size.height * .3;
    int? index;
    for (final entry in _handles.values) {
      final block = doc.blockById(entry.blockId);
      if (block?.kind != BlockKind.heading) continue;
      final rect = entry.globalBlockRect();
      if (rect != null && rect.bottom > top && rect.top <= limit) {
        limit = rect.top;
        index = doc.indexOfBlock(entry.blockId);
      }
    }
    return index;
  }

  /// Captures the topmost visible block relative to [viewportBox] before a mode
  /// switch so scroll position can be restored within `< 24px` (LP-2).
  ScrollAnchorSnapshot? captureScrollAnchor(
    RenderBox viewportBox,
    DocumentBuffer doc,
  ) {
    final viewportTop = viewportBox.localToGlobal(Offset.zero).dy;
    ScrollAnchorSnapshot? best;
    double bestScore = double.infinity;

    for (final handle in _handles.values) {
      final rect = handle.globalBlockRect();
      if (rect == null || rect.bottom < viewportTop) {
        continue;
      }
      final dist = (rect.top - viewportTop).abs();
      if (dist < bestScore) {
        final idx = doc.indexOfBlock(handle.blockId);
        if (idx >= 0) {
          bestScore = dist;
          best = ScrollAnchorSnapshot(
            blockId: handle.blockId,
            blockIndex: idx,
            offsetFromViewportTop: rect.top - viewportTop,
          );
        }
      }
    }
    return best;
  }
}
