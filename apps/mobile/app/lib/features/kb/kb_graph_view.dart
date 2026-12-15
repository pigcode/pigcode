import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';
import 'kb_editor_view.dart';
import 'kb_query_controller.dart';

/// Positioned vertex inside [KbForceGraphLayout].
final class KbGraphLayoutNode {
  KbGraphLayoutNode({
    required this.node,
    required this.x,
    required this.y,
    required this.radius,
    required this.isCenter,
  });

  final KbGraphNode node;
  double x;
  double y;
  double vx = 0;
  double vy = 0;
  final double radius;
  final bool isCenter;
}

/// Resolved index-based edge inside [KbForceGraphLayout].
final class KbGraphLayoutEdge {
  const KbGraphLayoutEdge({
    required this.sourceIndex,
    required this.targetIndex,
    required this.kind,
    required this.weight,
  });

  final int sourceIndex;
  final int targetIndex;
  final KbLinkKind kind;
  final int weight;
}

/// Pure-Dart Fruchterman-Reingold force-directed layout engine engineered to
/// settle 500+ Knowledge Base nodes smoothly without jank (using spatial cell
/// bucketing when node count exceeds 100).
final class KbForceGraphLayout {
  KbForceGraphLayout._({
    required this.nodes,
    required this.edges,
    required this.adjacency,
    required this.idealLength,
    required this.temperature,
    required this.areaHalfSpan,
  });

  factory KbForceGraphLayout.fromResult(
    KbGraphResult graph, {
    double canvasSpan = 960.0,
  }) {
    final n = graph.nodes.length;
    final areaHalfSpan = math.max(canvasSpan * 0.5, math.sqrt(math.max(1, n)) * 42.0);
    final idealLength = math.max(
      42.0,
      math.min(115.0, (areaHalfSpan * 1.4) / math.sqrt(math.max(1, n))),
    );

    final idToIndex = <String, int>{};
    final layoutNodes = <KbGraphLayoutNode>[];
    const goldenAngle = 2.399963229728653;

    for (var i = 0; i < n; i++) {
      final raw = graph.nodes[i];
      idToIndex[raw.id] = i;
      final isCenter =
          graph.centerNodeId != null && raw.id == graph.centerNodeId;
      final radius =
          (6.5 + math.min(9.5, math.sqrt(math.max(0, raw.degree)) * 2.4)) +
          (isCenter ? 2.5 : 0.0);

      double x;
      double y;
      if (isCenter) {
        x = 0;
        y = 0;
      } else {
        final r = (idealLength * 0.65) * math.sqrt(i + 1);
        final theta = i * goldenAngle;
        x = math.cos(theta) * r;
        y = math.sin(theta) * r;
      }

      layoutNodes.add(
        KbGraphLayoutNode(
          node: raw,
          x: x,
          y: y,
          radius: radius,
          isCenter: isCenter,
        ),
      );
    }

    final adjacency = List<Set<int>>.generate(n, (_) => <int>{});
    final layoutEdges = <KbGraphLayoutEdge>[];
    for (final edge in graph.edges) {
      final src = idToIndex[edge.source];
      final dst = idToIndex[edge.target];
      if (src == null || dst == null || src == dst) {
        continue;
      }
      adjacency[src].add(dst);
      adjacency[dst].add(src);
      layoutEdges.add(
        KbGraphLayoutEdge(
          sourceIndex: src,
          targetIndex: dst,
          kind: edge.kind,
          weight: edge.weight,
        ),
      );
    }

    return KbForceGraphLayout._(
      nodes: layoutNodes,
      edges: layoutEdges,
      adjacency: adjacency,
      idealLength: idealLength,
      temperature: math.max(24.0, idealLength * 0.85),
      areaHalfSpan: areaHalfSpan,
    );
  }

  final List<KbGraphLayoutNode> nodes;
  final List<KbGraphLayoutEdge> edges;
  final List<Set<int>> adjacency;
  final double idealLength;
  final double areaHalfSpan;
  double temperature;
  int? pinnedNodeIndex;

  /// Runs [iterations] Fruchterman-Reingold relaxation steps synchronously.
  void settle(int iterations) {
    for (var i = 0; i < iterations; i++) {
      if (!step()) {
        break;
      }
    }
  }

  /// Advances one force-directed iteration. Returns `true` if nodes are still
  /// cooling/moving noticeably.
  bool step() {
    final n = nodes.length;
    if (n <= 1 || temperature < 0.25) {
      return false;
    }

    final dispX = List<double>.filled(n, 0.0);
    final dispY = List<double>.filled(n, 0.0);
    final k = idealLength;
    final kSq = k * k;

    // 1. Repulsive forces (exact pairwise for <= 100 nodes; spatial hash grid
    //    over 2.4*k neighborhood for 101..1000+ nodes to guarantee 60fps).
    if (n <= 100) {
      for (var i = 0; i < n; i++) {
        final a = nodes[i];
        for (var j = i + 1; j < n; j++) {
          final b = nodes[j];
          final dx = a.x - b.x;
          final dy = a.y - b.y;
          final distSq = dx * dx + dy * dy + 0.01;
          final dist = math.sqrt(distSq);
          final force = kSq / dist;
          final fx = (dx / dist) * force;
          final fy = (dy / dist) * force;
          dispX[i] += fx;
          dispY[i] += fy;
          dispX[j] -= fx;
          dispY[j] -= fy;
        }
      }
    } else {
      final cellSize = k * 2.4;
      final grid = <int, List<int>>{};
      int packCell(int cx, int cy) => ((cx + 32768) << 16) | ((cy + 32768) & 0xFFFF);
      for (var i = 0; i < n; i++) {
        final cx = (nodes[i].x / cellSize).floor();
        final cy = (nodes[i].y / cellSize).floor();
        grid.putIfAbsent(packCell(cx, cy), () => <int>[]).add(i);
      }
      final maxRangeSq = (cellSize * 1.5) * (cellSize * 1.5);
      for (var i = 0; i < n; i++) {
        final a = nodes[i];
        final cx = (a.x / cellSize).floor();
        final cy = (a.y / cellSize).floor();
        for (var ox = -1; ox <= 1; ox++) {
          for (var oy = -1; oy <= 1; oy++) {
            final bucket = grid[packCell(cx + ox, cy + oy)];
            if (bucket == null) {
              continue;
            }
            for (final j in bucket) {
              if (j <= i) {
                continue;
              }
              final b = nodes[j];
              final dx = a.x - b.x;
              final dy = a.y - b.y;
              final distSq = dx * dx + dy * dy + 0.01;
              if (distSq > maxRangeSq) {
                continue;
              }
              final dist = math.sqrt(distSq);
              final force = (kSq * 0.75) / dist;
              final fx = (dx / dist) * force;
              final fy = (dy / dist) * force;
              dispX[i] += fx;
              dispY[i] += fy;
              dispX[j] -= fx;
              dispY[j] -= fy;
            }
          }
        }
      }
    }

    // 2. Attractive spring forces along edges.
    for (final edge in edges) {
      final a = nodes[edge.sourceIndex];
      final b = nodes[edge.targetIndex];
      final dx = a.x - b.x;
      final dy = a.y - b.y;
      final dist = math.sqrt(dx * dx + dy * dy + 0.01);
      final weightBoost = 1.0 + math.min(edge.weight, 4) * 0.15;
      final force = (dist * dist / k) * 0.55 * weightBoost;
      final fx = (dx / dist) * force;
      final fy = (dy / dist) * force;
      dispX[edge.sourceIndex] -= fx;
      dispY[edge.sourceIndex] -= fy;
      dispX[edge.targetIndex] += fx;
      dispY[edge.targetIndex] += fy;
    }

    // 3. Gentle central gravity keeping disconnected islands readable.
    const gravity = 0.08;
    var maxMove = 0.0;
    for (var i = 0; i < n; i++) {
      final node = nodes[i];
      if (i == pinnedNodeIndex || node.isCenter) {
        continue;
      }
      final gx = dispX[i] - node.x * gravity;
      final gy = dispY[i] - node.y * gravity;
      final mag = math.sqrt(gx * gx + gy * gy);
      if (mag > 0.001) {
        final stepLen = math.min(mag, temperature);
        final mx = (gx / mag) * stepLen;
        final my = (gy / mag) * stepLen;
        node.x = (node.x + mx).clamp(-areaHalfSpan, areaHalfSpan);
        node.y = (node.y + my).clamp(-areaHalfSpan, areaHalfSpan);
        if (stepLen > maxMove) {
          maxMove = stepLen;
        }
      }
    }

    temperature *= 0.92;
    return maxMove > 0.35 && temperature >= 0.25;
  }

  /// Finds the topmost node whose circle (expanded by [extraSlop]) covers
  /// [worldPos], returning its index or `null`.
  int? hitTest(Offset worldPos, {double extraSlop = 12.0}) {
    int? bestIdx;
    var bestDistSq = double.infinity;
    for (var i = nodes.length - 1; i >= 0; i--) {
      final n = nodes[i];
      final dx = worldPos.dx - n.x;
      final dy = worldPos.dy - n.y;
      final r = n.radius + extraSlop;
      final dSq = dx * dx + dy * dy;
      if (dSq <= r * r && dSq < bestDistSq) {
        bestDistSq = dSq;
        bestIdx = i;
      }
    }
    return bestIdx;
  }

  /// Bounding box covering all layout nodes in world coordinates.
  Rect computeBounds() {
    if (nodes.isEmpty) {
      return const Rect.fromLTWH(-120, -120, 240, 240);
    }
    var minX = double.infinity;
    var maxX = double.negativeInfinity;
    var minY = double.infinity;
    var maxY = double.negativeInfinity;
    for (final n in nodes) {
      if (n.x - n.radius < minX) minX = n.x - n.radius;
      if (n.x + n.radius > maxX) maxX = n.x + n.radius;
      if (n.y - n.radius < minY) minY = n.y - n.radius;
      if (n.y + n.radius > maxY) maxY = n.y + n.radius;
    }
    return Rect.fromLTRB(minX - 48, minY - 48, maxX + 48, maxY + 48);
  }
}

/// Monochrome Graphite Obsidian `CustomPainter` rendering force-directed edges,
/// degree-scaled vertices, dashed ghost nodes, and crisp uncluttered labels.
class KbGraphPainter extends CustomPainter {
  const KbGraphPainter({
    required this.layout,
    required this.colors,
    required this.originOffset,
    this.selectedIndex,
    this.highlightedIndices = const <int>{},
    this.zoomScale = 1.0,
  });

  final KbForceGraphLayout layout;
  final PigcodeColors colors;
  final Offset originOffset;
  final int? selectedIndex;
  final Set<int> highlightedIndices;
  final double zoomScale;

  @override
  void paint(Canvas canvas, Size size) {
    final nodes = layout.nodes;
    if (nodes.isEmpty) {
      return;
    }

    canvas.save();
    canvas.translate(originOffset.dx, originOffset.dy);

    final focusActive =
        selectedIndex != null || highlightedIndices.isNotEmpty;
    final focusedSet = <int>{
      ...highlightedIndices,
      ?selectedIndex,
      if (selectedIndex != null && selectedIndex! < layout.adjacency.length)
        ...layout.adjacency[selectedIndex!],
    };

    // 1. Edges
    final baseEdgePaint = Paint()
      ..color = colors.controlBorder.withValues(alpha: focusActive ? 0.22 : 0.65)
      ..strokeWidth = 0.85
      ..style = PaintingStyle.stroke;
    final accentEdgePaint = Paint()
      ..color = colors.textPrimary.withValues(alpha: 0.72)
      ..strokeWidth = 1.4
      ..style = PaintingStyle.stroke;

    for (final edge in layout.edges) {
      final a = nodes[edge.sourceIndex];
      final b = nodes[edge.targetIndex];
      final isHighlighted =
          selectedIndex != null &&
          (edge.sourceIndex == selectedIndex ||
              edge.targetIndex == selectedIndex);
      canvas.drawLine(
        Offset(a.x, a.y),
        Offset(b.x, b.y),
        isHighlighted ? accentEdgePaint : baseEdgePaint,
      );
    }

    // 2. Vertices
    final realFill = Paint()..style = PaintingStyle.fill;
    final ghostStroke = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.25;
    final centerRing = Paint()
      ..color = colors.textPrimary.withValues(alpha: 0.24)
      ..style = PaintingStyle.stroke
      ..strokeWidth = 2.0;

    for (var i = 0; i < nodes.length; i++) {
      final item = nodes[i];
      final isSelected = i == selectedIndex;
      final isFocused = !focusActive || focusedSet.contains(i);
      final alpha = isFocused ? 1.0 : 0.24;
      final pos = Offset(item.x, item.y);

      if (item.node.isGhost) {
        realFill.color = colors.canvas;
        canvas.drawCircle(pos, item.radius, realFill);
        ghostStroke.color = colors.textMuted.withValues(alpha: alpha);
        _drawDashedCircle(canvas, pos, item.radius, ghostStroke);
      } else {
        realFill.color = (isSelected || item.isCenter
                ? colors.textPrimary
                : colors.textSecondary)
            .withValues(alpha: alpha);
        canvas.drawCircle(pos, item.radius, realFill);
        if (item.isCenter || isSelected) {
          canvas.drawCircle(pos, item.radius + 3.5, centerRing);
        }
      }
    }

    // 3. Labels (selective density to keep 500+ node graphs clean & fast).
    final maxLabels = nodes.length <= 45
        ? nodes.length
        : (zoomScale >= 1.35 ? 60 : 24);
    final labelCandidates = <int>[];
    for (var i = 0; i < nodes.length; i++) {
      final item = nodes[i];
      if (item.isCenter ||
          i == selectedIndex ||
          highlightedIndices.contains(i) ||
          (selectedIndex != null && focusedSet.contains(i))) {
        labelCandidates.add(i);
      }
    }
    if (labelCandidates.length < maxLabels) {
      final remaining = List<int>.generate(nodes.length, (i) => i)
        ..sort((a, b) => nodes[b].node.degree.compareTo(nodes[a].node.degree));
      for (final idx in remaining) {
        if (labelCandidates.length >= maxLabels) {
          break;
        }
        if (!labelCandidates.contains(idx)) {
          labelCandidates.add(idx);
        }
      }
    }

    final textStyleBase = TextStyle(
      fontSize: 11,
      height: 1.2,
      color: colors.textPrimary,
      fontWeight: FontWeight.w500,
    );
    for (final idx in labelCandidates) {
      final item = nodes[idx];
      final isFocused = !focusActive || focusedSet.contains(idx);
      final rawLabel = item.node.label.trim().isNotEmpty
          ? item.node.label.trim()
          : (item.node.relPath != null
                ? kbFilenameStem(item.node.relPath!)
                : item.node.id);
      final shortLabel = rawLabel.length > 22
          ? '${rawLabel.substring(0, 21)}…'
          : rawLabel;
      final painter = TextPainter(
        text: TextSpan(
          text: shortLabel,
          style: textStyleBase.copyWith(
            fontWeight: (item.isCenter || idx == selectedIndex)
                ? FontWeight.w600
                : FontWeight.w400,
            color: (item.node.isGhost ? colors.textMuted : colors.textPrimary)
                .withValues(alpha: isFocused ? 0.92 : 0.28),
          ),
        ),
        maxLines: 1,
        textDirection: TextDirection.ltr,
      )..layout(maxWidth: 160);
      painter.paint(
        canvas,
        Offset(
          item.x - painter.width * 0.5,
          item.y + item.radius + 4.0,
        ),
      );
    }

    canvas.restore();
  }

  void _drawDashedCircle(
    Canvas canvas,
    Offset center,
    double radius,
    Paint paint,
  ) {
    const segments = 10;
    const step = (math.pi * 2) / segments;
    final rect = Rect.fromCircle(center: center, radius: radius);
    for (var i = 0; i < segments; i++) {
      canvas.drawArc(rect, i * step, step * 0.52, false, paint);
    }
  }

  @override
  bool shouldRepaint(covariant KbGraphPainter oldDelegate) => true;
}

/// Interactive pure-Dart `CustomPainter` + `InteractiveViewer` graph canvas
/// supporting pinch-zoom, pan, node selection, tap-to-open, and ghost creation.
class KbGraphCanvas extends StatefulWidget {
  const KbGraphCanvas({
    super.key,
    required this.graph,
    required this.onTapNode,
    this.highlightQuery = '',
    this.canvasKey,
  });

  final KbGraphResult graph;
  final ValueChanged<KbGraphNode> onTapNode;
  final String highlightQuery;
  final Key? canvasKey;

  @override
  State<KbGraphCanvas> createState() => KbGraphCanvasState();
}

class KbGraphCanvasState extends State<KbGraphCanvas> {
  static const double _worldSize = 1800.0;
  static const Offset _worldOrigin = Offset(_worldSize * 0.5, _worldSize * 0.5);

  late KbForceGraphLayout _layout;
  final TransformationController _transform = TransformationController();
  int? _selectedIndex;
  double _zoomScale = 1.0;
  bool _initialFitApplied = false;

  @override
  void initState() {
    super.initState();
    _rebuildLayout();
    _transform.addListener(_onTransformChanged);
  }

  @override
  void didUpdateWidget(covariant KbGraphCanvas oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.graph != widget.graph) {
      _selectedIndex = null;
      _initialFitApplied = false;
      _rebuildLayout();
    }
  }

  @override
  void dispose() {
    _transform.removeListener(_onTransformChanged);
    _transform.dispose();
    super.dispose();
  }

  void _rebuildLayout() {
    _layout = KbForceGraphLayout.fromResult(widget.graph);
    final iterations = widget.graph.nodes.length > 250 ? 45 : 80;
    _layout.settle(iterations);
  }

  void _onTransformChanged() {
    final scale = _transform.value.getMaxScaleOnAxis();
    if ((scale - _zoomScale).abs() > 0.08 && mounted) {
      setState(() => _zoomScale = scale);
    }
  }

  /// Fits all laid-out vertices neatly inside the current viewport.
  void resetView(Size viewportSize) {
    if (viewportSize.width <= 0 || viewportSize.height <= 0) {
      return;
    }
    final bounds = _layout.computeBounds();
    final scaleX = viewportSize.width / math.max(120.0, bounds.width);
    final scaleY = viewportSize.height / math.max(120.0, bounds.height);
    final scale = math.min(scaleX, scaleY).clamp(0.32, 1.45);
    final cx = _worldOrigin.dx + bounds.center.dx;
    final cy = _worldOrigin.dy + bounds.center.dy;
    final tx = viewportSize.width * 0.5 - cx * scale;
    final ty = viewportSize.height * 0.5 - cy * scale;
    _transform.value = Matrix4.identity()
      ..setEntry(0, 0, scale)
      ..setEntry(1, 1, scale)
      ..setEntry(0, 3, tx)
      ..setEntry(1, 3, ty);
    _zoomScale = scale;
  }

  Set<int> _computeSearchHighlights() {
    final q = widget.highlightQuery.trim().toLowerCase();
    if (q.isEmpty) {
      return const <int>{};
    }
    final hits = <int>{};
    for (var i = 0; i < _layout.nodes.length; i++) {
      final n = _layout.nodes[i].node;
      if (n.label.toLowerCase().contains(q) ||
          (n.relPath ?? '').toLowerCase().contains(q) ||
          n.tags.any((t) => t.toLowerCase().contains(q))) {
        hits.add(i);
      }
    }
    return hits;
  }

  void _handleTapUp(TapUpDetails details) {
    final scenePoint = _transform.toScene(details.localPosition);
    final worldPoint = scenePoint - _worldOrigin;
    final hitIdx = _layout.hitTest(worldPoint, extraSlop: 16.0 / _zoomScale);
    if (hitIdx == null) {
      if (_selectedIndex != null) {
        setState(() => _selectedIndex = null);
      }
      return;
    }
    setState(() => _selectedIndex = hitIdx);
    widget.onTapNode(_layout.nodes[hitIdx].node);
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final highlights = _computeSearchHighlights();

    if (widget.graph.nodes.isEmpty) {
      return Center(
        child: Text(
          '当前图谱暂无节点',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }

    return LayoutBuilder(
      builder: (context, constraints) {
        final viewportSize = Size(constraints.maxWidth, constraints.maxHeight);
        if (!_initialFitApplied &&
            viewportSize.width > 0 &&
            viewportSize.height > 0) {
          _initialFitApplied = true;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) {
              resetView(viewportSize);
            }
          });
        }

        return GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTapUp: _handleTapUp,
          child: InteractiveViewer(
            key: widget.canvasKey ?? const ValueKey<String>('kb-graph-canvas'),
            transformationController: _transform,
            constrained: false,
            minScale: 0.25,
            maxScale: 4.0,
            boundaryMargin: const EdgeInsets.all(600),
            child: SizedBox(
              width: _worldSize,
              height: _worldSize,
              child: CustomPaint(
                painter: KbGraphPainter(
                  layout: _layout,
                  colors: colors,
                  originOffset: _worldOrigin,
                  selectedIndex: _selectedIndex,
                  highlightedIndices: highlights,
                  zoomScale: _zoomScale,
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Local neighborhood graph panel embedded inside `KbInspectorSheet`'s 5th tab.
class KbLocalGraphPanel extends ConsumerStatefulWidget {
  const KbLocalGraphPanel({
    super.key,
    required this.onOpenNotePath,
    required this.onCreateGhostNote,
  });

  final ValueChanged<String> onOpenNotePath;
  final ValueChanged<String> onCreateGhostNote;

  @override
  ConsumerState<KbLocalGraphPanel> createState() => _KbLocalGraphPanelState();
}

class _KbLocalGraphPanelState extends ConsumerState<KbLocalGraphPanel> {
  KbGraphNode? _selectedNode;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (mounted) {
        unawaited(ref.read(kbProvider.notifier).loadLocalGraph());
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final notifier = ref.read(kbProvider.notifier);
    final graph = kbState.localGraph;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 8, 12, 8),
          child: Row(
            children: <Widget>[
              SizedBox(
                width: 132,
                child: PigcodeInlineChoiceBar<int>(
                  key: const ValueKey<String>('kb-local-graph-depth'),
                  selected: kbState.localGraphDepth,
                  onChanged: (nextDepth) {
                    setState(() => _selectedNode = null);
                    unawaited(notifier.loadLocalGraph(depth: nextDepth));
                  },
                  options: const <({int value, String label, IconData? icon})>[
                    (value: 1, label: '1 跳', icon: null),
                    (value: 2, label: '2 跳', icon: null),
                  ],
                ),
              ),
              const Spacer(),
              if (graph != null)
                Text(
                  '${graph.nodes.length} 节点 · ${graph.edges.length} 边',
                  style: TextStyle(fontSize: 12, color: colors.textMuted),
                ),
            ],
          ),
        ),
        const PigcodeHairline(),
        Expanded(
          child: kbState.isLoadingLocalGraph && graph == null
              ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
              : graph == null
              ? Center(
                  child: Text(
                    '暂无局部图谱数据',
                    style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                  ),
                )
              : KbGraphCanvas(
                  canvasKey: const ValueKey<String>('kb-local-graph-canvas'),
                  graph: graph,
                  onTapNode: (node) {
                    setState(() => _selectedNode = node);
                    if (!node.isGhost && node.relPath != null) {
                      widget.onOpenNotePath(node.relPath!);
                    }
                  },
                ),
        ),
        if (_selectedNode != null && _selectedNode!.isGhost)
          Container(
            decoration: BoxDecoration(
              color: colors.elevated,
              border: Border(top: BorderSide(color: colors.hairline, width: 0.5)),
            ),
            padding: const EdgeInsets.fromLTRB(16, 8, 12, 8),
            child: Row(
              children: <Widget>[
                Expanded(
                  child: Text(
                    '未创建笔记：${_selectedNode!.label}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 13, color: colors.textSecondary),
                  ),
                ),
                FilledButton(
                  key: const ValueKey<String>('kb-graph-create-ghost-button'),
                  onPressed: () {
                    final target = _selectedNode!.relPath ??
                        '${_selectedNode!.label}.md';
                    widget.onCreateGhostNote(target);
                  },
                  style: FilledButton.styleFrom(
                    padding: const EdgeInsets.symmetric(horizontal: 12),
                    minimumSize: const Size(0, 32),
                  ),
                  child: const Text('创建笔记', style: TextStyle(fontSize: 12.5)),
                ),
              ],
            ),
          ),
      ],
    );
  }
}

/// Full-screen Global Knowledge Base Force-Directed Graph page preserving
/// Obsidian Mobile Simplicity (single `44pt` top bar, pinch-zoom & pan,
/// monochrome styling, filter sheet, and tap-to-open).
class KbGlobalGraphPage extends ConsumerStatefulWidget {
  const KbGlobalGraphPage({
    super.key,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  ConsumerState<KbGlobalGraphPage> createState() => _KbGlobalGraphPageState();
}

class _KbGlobalGraphPageState extends ConsumerState<KbGlobalGraphPage> {
  final GlobalKey<KbGraphCanvasState> _canvasKey =
      GlobalKey<KbGraphCanvasState>();
  late final _searchController=KbQueryController((_)=>setState((){}));

  bool _searchVisible = false;
  bool _includeGhosts = true;
  String? _folderFilter;
  final Set<String> _selectedTypes = <String>{};
  final Set<String> _selectedTags = <String>{};
  KbGraphNode? _selectedNode;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (mounted) {
        unawaited(_reloadGraph());
      }
    });
  }

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  Future<void> _reloadGraph() {
    return ref
        .read(kbProvider.notifier)
        .loadGlobalGraph(
          includeGhosts: _includeGhosts,
          folderPrefix: _folderFilter,
          tags: _selectedTags.toList(growable: false),
          noteTypes: _selectedTypes.toList(growable: false),
        );
  }

  Future<void> _openNotePath(String relPath) async {
    final tab = await ref.read(kbProvider.notifier).openNote(relPath);
    if (tab != null && mounted) {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => KbNoteEditorPage(
            onNavigateToHosts: widget.onNavigateToHosts,
            onNavigateToThreads: widget.onNavigateToThreads == null
                ? null
                : () {
                    Navigator.of(context).popUntil((route) => route.isFirst);
                    widget.onNavigateToThreads!();
                  },
          ),
        ),
      );
    }
  }

  Future<void> _createGhostNote(KbGraphNode node) async {
    final raw = (node.relPath != null && node.relPath!.trim().isNotEmpty)
        ? node.relPath!
        : '${node.label.trim()}.md';
    final tab = await ref
        .read(kbProvider.notifier)
        .createNote(relPath: raw, body: '');
    if (tab != null && mounted) {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => KbNoteEditorPage(
            autofocusInlineTitle: false,
            onNavigateToHosts: widget.onNavigateToHosts,
            onNavigateToThreads: widget.onNavigateToThreads == null
                ? null
                : () {
                    Navigator.of(context).popUntil((route) => route.isFirst);
                    widget.onNavigateToThreads!();
                  },
          ),
        ),
      );
    }
  }

  Future<void> _showFilterSheet(KbState kbState) async {
    final colors = PigcodeColors.of(context);
    var localGhosts = _includeGhosts;
    String? localFolder = _folderFilter;
    final localTypes = Set<String>.of(_selectedTypes);
    final localTags = Set<String>.of(_selectedTags);

    final applied = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      builder: (sheetCtx) => StatefulBuilder(
        builder: (sheetCtx, setSheetState) {
          final folders = kbState.folderPaths;
          final tags = kbState.tagCounts.keys.toList()..sort();
          return SafeArea(
            top: false,
            child: Padding(
              key: const ValueKey<String>('kb-graph-filter-sheet'),
              padding: const EdgeInsets.fromLTRB(20, 14, 20, 16),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      Text(
                        '图谱过滤',
                        style: TextStyle(
                          fontSize: 16,
                          fontWeight: FontWeight.w600,
                          color: colors.textPrimary,
                        ),
                      ),
                      const Spacer(),
                      TextButton(
                        key: const ValueKey<String>('kb-graph-filter-reset'),
                        onPressed: () {
                          setSheetState(() {
                            localGhosts = true;
                            localFolder = null;
                            localTypes.clear();
                            localTags.clear();
                          });
                        },
                        child: const Text('重置'),
                      ),
                    ],
                  ),
                  const PigcodeHairline(),
                  SwitchListTile.adaptive(
                    key: const ValueKey<String>('kb-graph-ghost-switch'),
                    contentPadding: EdgeInsets.zero,
                    title: Text(
                      '显示未创建幽灵节点',
                      style: TextStyle(fontSize: 14, color: colors.textPrimary),
                    ),
                    value: localGhosts,
                    onChanged: (v) => setSheetState(() => localGhosts = v),
                  ),
                  if (kbState.noteTypes.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 8),
                    Text(
                      '笔记类型',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        color: colors.textMuted,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: <Widget>[
                        for (final t in kbState.noteTypes)
                          FilterChip(
                            key: ValueKey<String>('kb-graph-filter-type-${t.slug}'),
                            label: Text(t.name, style: const TextStyle(fontSize: 12)),
                            selected: localTypes.contains(t.slug),
                            onSelected: (sel) => setSheetState(() {
                              if (sel) {
                                localTypes.add(t.slug);
                              } else {
                                localTypes.remove(t.slug);
                              }
                            }),
                          ),
                      ],
                    ),
                  ],
                  if (tags.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 10),
                    Text(
                      '标签',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        color: colors.textMuted,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: <Widget>[
                        for (final tag in tags.take(16))
                          FilterChip(
                            key: ValueKey<String>('kb-graph-filter-tag-$tag'),
                            label: Text('#$tag', style: const TextStyle(fontSize: 12)),
                            selected: localTags.contains(tag),
                            onSelected: (sel) => setSheetState(() {
                              if (sel) {
                                localTags.add(tag);
                              } else {
                                localTags.remove(tag);
                              }
                            }),
                          ),
                      ],
                    ),
                  ],
                  if (folders.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 10),
                    Text(
                      '目录',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        color: colors.textMuted,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: <Widget>[
                        for (final folder in folders.take(12))
                          ChoiceChip(
                            key: ValueKey<String>('kb-graph-filter-folder-$folder'),
                            label: Text(folder, style: const TextStyle(fontSize: 12)),
                            selected: localFolder == folder,
                            onSelected: (sel) => setSheetState(
                              () => localFolder = sel ? folder : null,
                            ),
                          ),
                      ],
                    ),
                  ],
                  const SizedBox(height: 14),
                  FilledButton(
                    key: const ValueKey<String>('kb-graph-filter-apply'),
                    onPressed: () => Navigator.of(sheetCtx).pop(true),
                    child: const Text('应用过滤'),
                  ),
                ],
              ),
            ),
          );
        },
      ),
    );

    if (applied == true && mounted) {
      setState(() {
        _includeGhosts = localGhosts;
        _folderFilter = localFolder;
        _selectedTypes
          ..clear()
          ..addAll(localTypes);
        _selectedTags
          ..clear()
          ..addAll(localTags);
        _selectedNode = null;
      });
      await _reloadGraph();
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final graph = kbState.globalGraph;
    final hasActiveFilters =
        !_includeGhosts ||
        _folderFilter != null ||
        _selectedTypes.isNotEmpty ||
        _selectedTags.isNotEmpty;

    return Scaffold(
      key: const ValueKey<String>('kb-global-graph-page'),
      backgroundColor: colors.canvas,
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          SafeArea(
            bottom: false,
            child: Container(
              height: 44,
              decoration: BoxDecoration(
                color: colors.canvas,
                border: Border(
                  bottom: BorderSide(color: colors.hairline, width: 0.5),
                ),
              ),
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: Row(
                children: <Widget>[
                  IconButton(
                    key: const ValueKey<String>('kb-graph-back'),
                    tooltip:'返回知识库',
                    onPressed: () => Navigator.of(context).maybePop(),
                    icon: Icon(
                      Icons.chevron_left_rounded,
                      size: 24,
                      color: colors.textPrimary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                  Expanded(
                    child: Row(
                      children: <Widget>[
                        Text(
                          '全局图谱',
                          style: TextStyle(
                            fontSize: 15.5,
                            fontWeight: FontWeight.w600,
                            color: colors.textPrimary,
                          ),
                        ),
                        if (graph != null) ...<Widget>[
                          const SizedBox(width: 8),
                          Text(
                            '${graph.nodes.length} 节点 · ${graph.edges.length} 边',
                            style: TextStyle(
                              fontSize: 12,
                              color: colors.textMuted,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-graph-search-toggle'),
                    tooltip: '高亮节点',
                    onPressed: () {
                      setState(() {
                        _searchVisible = !_searchVisible;
                        if (!_searchVisible) {
                          _searchController.reset();
                        }
                      });
                    },
                    icon: Icon(
                      Icons.search_rounded,
                      size: 20,
                      color: _searchVisible
                          ? colors.textPrimary
                          : colors.textSecondary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-graph-filter-button'),
                    tooltip: '过滤图谱',
                    onPressed: () => unawaited(_showFilterSheet(kbState)),
                    icon: Icon(
                      Icons.tune_rounded,
                      size: 20,
                      color: hasActiveFilters
                          ? colors.textPrimary
                          : colors.textSecondary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                ],
              ),
            ),
          ),
          if (_searchVisible)
            Container(
              decoration: BoxDecoration(
                color: colors.canvas,
                border: Border(
                  bottom: BorderSide(color: colors.hairline, width: 0.5),
                ),
              ),
              padding: const EdgeInsets.fromLTRB(16, 6, 12, 8),
              child: TextField(
                key: const ValueKey<String>('kb-graph-search-input'),
                controller: _searchController,
                autofocus: true,

                style: TextStyle(fontSize: 14, color: colors.textPrimary),
                decoration: InputDecoration(
                  hintText: '输入标题或标签高亮图谱节点…',
                  hintStyle: TextStyle(fontSize: 13.5, color: colors.textMuted),
                  isDense: true,
                  contentPadding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 8,
                  ),
                ),
              ),
            ),
          Expanded(
            child: kbState.isLoadingGlobalGraph && graph == null
                ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
                : graph == null
                ? Center(
                    child: Text(
                      '暂无图谱数据',
                      style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                    ),
                  )
                : KbGraphCanvas(
                    key: _canvasKey,
                    canvasKey: const ValueKey<String>('kb-global-graph-canvas'),
                    graph: graph,
                    highlightQuery: _searchController.query,
                    onTapNode: (node) => setState(() => _selectedNode = node),
                  ),
          ),
          if (_selectedNode != null)
            SafeArea(
              top: false,
              child: Container(
                key: const ValueKey<String>('kb-graph-selection-bar'),
                decoration: BoxDecoration(
                  color: colors.elevated,
                  border: Border(
                    top: BorderSide(color: colors.hairline, width: 0.5),
                  ),
                ),
                padding: const EdgeInsets.fromLTRB(16, 10, 12, 10),
                child: Row(
                  children: <Widget>[
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          Text(
                            _selectedNode!.label,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 14.5,
                              fontWeight: FontWeight.w600,
                              color: colors.textPrimary,
                            ),
                          ),
                          const SizedBox(height: 2),
                          Text(
                            _selectedNode!.isGhost
                                ? '幽灵节点 · 尚未创建'
                                : '关联 ${_selectedNode!.degree} 条链接',
                            style: TextStyle(
                              fontSize: 12,
                              color: colors.textMuted,
                            ),
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(width: 8),
                    FilledButton(
                      key: const ValueKey<String>('kb-graph-open-selected'),
                      onPressed: () {
                        final node = _selectedNode!;
                        if (node.isGhost) {
                          unawaited(_createGhostNote(node));
                        } else if (node.relPath != null) {
                          unawaited(_openNotePath(node.relPath!));
                        }
                      },
                      style: FilledButton.styleFrom(
                        minimumSize: const Size(0, 34),
                        padding: const EdgeInsets.symmetric(horizontal: 14),
                      ),
                      child: Text(
                        _selectedNode!.isGhost ? '创建笔记' : '打开笔记',
                        style: const TextStyle(fontSize: 13),
                      ),
                    ),
                  ],
                ),
              ),
            ),
        ],
      ),
    );
  }
}
