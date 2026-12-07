import 'dart:async';

import 'package:flutter/cupertino.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'block_layout_registry.dart';
import 'document_model.dart';
import 'editor_controller.dart';

/// Manages Flutter's native [SelectionOverlay] (platform teardrop drag handles
/// and adaptive Copy/Cut/Paste/Select All toolbar) across heterogeneous blocks
/// inside a virtualized `SliverList`, including viewport edge auto-scroll (LP-3).
class KbSelectionOverlayController {
  KbSelectionOverlayController({
    required this.controller,
    required this.registry,
    required this.scrollController,
    required this.viewportKey,
    required this.startHandleLayerLink,
    required this.endHandleLayerLink,
    required this.toolbarLayerLink,
  });

  final KbEditorController controller;
  final BlockLayoutRegistry registry;
  final ScrollController scrollController;
  final GlobalKey viewportKey;
  final LayerLink startHandleLayerLink;
  final LayerLink endHandleLayerLink;
  final LayerLink toolbarLayerLink;

  final ValueNotifier<bool> _startHandleVisible = ValueNotifier<bool>(false);
  final ValueNotifier<bool> _endHandleVisible = ValueNotifier<bool>(false);
  final ValueNotifier<bool> _toolbarVisible = ValueNotifier<bool>(false);
  final ClipboardStatusNotifier _clipboardStatus = ClipboardStatusNotifier();

  SelectionOverlay? _overlay;
  Timer? _edgeAutoScrollTimer;
  double _autoScrollVelocity = 0.0;
  bool _draggingStartHandle = false;
  bool _draggingEndHandle = false;
  Offset? _lastDragGlobalPosition;

  /// Latest handle coordinates in viewport-local space so `CompositedTransformTarget`
  /// anchors in the viewport Stack follow cross-block endpoints accurately.
  Offset startHandleLocalOffset = Offset.zero;
  Offset endHandleLocalOffset = Offset.zero;
  Offset toolbarLocalOffset = Offset.zero;

  bool get hasOverlay => _overlay != null;
  bool get isToolbarVisible => _overlay?.toolbarIsVisible ?? false;

  /// Ensures the native [SelectionOverlay] exists and synchronizes handle
  /// positions, visibility, and optional toolbar for the current [DocSelection].
  void syncOverlay(BuildContext context, {bool showToolbar = false}) {
    final sel = controller.selection;
    if (sel.isCollapsed) {
      hide();
      return;
    }

    final viewportBox = _viewportBox();
    if (viewportBox == null) {
      return;
    }

    final (startPos, endPos) = controller.document.orderedEndpoints(sel);
    final startGeom = registry.caretGeometry(startPos);
    final endGeom = registry.caretGeometry(endPos);

    if (startGeom != null) {
      startHandleLocalOffset = viewportBox.globalToLocal(
        startGeom.globalBottom,
      );
      _startHandleVisible.value = true;
    } else {
      _startHandleVisible.value = false;
    }

    if (endGeom != null) {
      endHandleLocalOffset = viewportBox.globalToLocal(endGeom.globalBottom);
      _endHandleVisible.value = true;
    } else {
      _endHandleVisible.value = false;
    }

    final anchorGeom = startGeom ?? endGeom;
    if (anchorGeom != null) {
      toolbarLocalOffset = viewportBox.globalToLocal(anchorGeom.globalTopLeft);
      _toolbarVisible.value = true;
    } else {
      _toolbarVisible.value = false;
    }

    final endpoints = <TextSelectionPoint>[
      if (startGeom != null)
        TextSelectionPoint(startGeom.globalBottom, TextDirection.ltr),
      if (endGeom != null)
        TextSelectionPoint(endGeom.globalBottom, TextDirection.ltr),
    ];

    final platform = Theme.of(context).platform;
    final controls =
        platform == TargetPlatform.iOS || platform == TargetPlatform.macOS
        ? cupertinoTextSelectionHandleControls
        : materialTextSelectionHandleControls;

    _overlay ??= SelectionOverlay(
      context: context,
      startHandleType: TextSelectionHandleType.left,
      lineHeightAtStart: startGeom?.lineHeight ?? 22.0,
      startHandlesVisible: _startHandleVisible,
      onStartHandleDragStart: (details) =>
          _onHandleDragStart(isStart: true, globalPos: details.globalPosition),
      onStartHandleDragUpdate: (details) =>
          _onHandleDragUpdate(isStart: true, globalPos: details.globalPosition),
      onStartHandleDragEnd: (_) => _onHandleDragEnd(),
      endHandleType: TextSelectionHandleType.right,
      lineHeightAtEnd: endGeom?.lineHeight ?? 22.0,
      endHandlesVisible: _endHandleVisible,
      onEndHandleDragStart: (details) =>
          _onHandleDragStart(isStart: false, globalPos: details.globalPosition),
      onEndHandleDragUpdate: (details) =>
          _onHandleDragUpdate(isStart: false, globalPos: details.globalPosition),
      onEndHandleDragEnd: (_) => _onHandleDragEnd(),
      toolbarVisible: _toolbarVisible,
      selectionEndpoints: endpoints,
      selectionControls: controls,
      // Flutter's SelectionOverlay keeps selectionDelegate required even when
      // toolbar rendering uses contextMenuBuilder in showToolbar().
      // ignore: deprecated_member_use
      selectionDelegate: null,
      clipboardStatus: _clipboardStatus,
      startHandleLayerLink: startHandleLayerLink,
      endHandleLayerLink: endHandleLayerLink,
      toolbarLayerLink: toolbarLayerLink,
    );

    _overlay!
      ..startHandleType = TextSelectionHandleType.left
      ..endHandleType = TextSelectionHandleType.right
      ..lineHeightAtStart = startGeom?.lineHeight ?? 22.0
      ..lineHeightAtEnd = endGeom?.lineHeight ?? 22.0
      ..selectionEndpoints = endpoints
      ..showHandles();

    if (showToolbar && !_draggingStartHandle && !_draggingEndHandle) {
      final menuAnchor =
          (startGeom ?? endGeom)?.globalTopLeft ?? const Offset(80, 120);
      _overlay!.showToolbar(
        context: context,
        contextMenuBuilder: (menuContext) => _buildAdaptiveToolbar(
          menuContext,
          menuAnchor,
        ),
      );
    }
  }

  /// Programmatically drives a selection handle drag to [globalPosition] (used
  /// by native handle drag gestures AND automated LP-3 cross-block handle tests).
  void dragHandleTo({
    required bool isStartHandle,
    required Offset globalPosition,
  }) {
    final hit = registry.hitTestDocumentGlobal(
      globalPosition,
      controller.document,
    );
    if (hit == null) {
      return;
    }
    final (start, end) = controller.document.orderedEndpoints();
    final nextSelection = isStartHandle
        ? DocSelection(anchor: end, focus: hit)
        : DocSelection(anchor: start, focus: hit);
    controller.setSelection(nextSelection);
    _updateEdgeAutoScroll(globalPosition);
  }

  void hide() {
    _stopEdgeAutoScroll();
    _startHandleVisible.value = false;
    _endHandleVisible.value = false;
    _toolbarVisible.value = false;
    _overlay?.hide();
  }

  void dispose() {
    _stopEdgeAutoScroll();
    _overlay?.dispose();
    _overlay = null;
    _startHandleVisible.dispose();
    _endHandleVisible.dispose();
    _toolbarVisible.dispose();
    _clipboardStatus.dispose();
  }

  Widget _buildAdaptiveToolbar(BuildContext context, Offset primaryAnchor) {
    final isReadOnly = controller.mode == ViewMode.reading;
    final items = <ContextMenuButtonItem>[
      ContextMenuButtonItem(
        type: ContextMenuButtonType.copy,
        label: '拷贝 Markdown',
        onPressed: () {
          final md = controller.copySelectedMarkdown();
          unawaited(Clipboard.setData(ClipboardData(text: md)));
          hide();
        },
      ),
      if (!isReadOnly)
        ContextMenuButtonItem(
          type: ContextMenuButtonType.cut,
          label: '剪切',
          onPressed: () {
            final md = controller.cutSelectedMarkdown();
            unawaited(Clipboard.setData(ClipboardData(text: md)));
            hide();
          },
        ),
      if (!isReadOnly)
        ContextMenuButtonItem(
          type: ContextMenuButtonType.paste,
          label: '粘贴',
          onPressed: () {
            unawaited(_pasteFromClipboard());
            hide();
          },
        ),
      ContextMenuButtonItem(
        type: ContextMenuButtonType.selectAll,
        label: '全选',
        onPressed: controller.selectAll,
      ),
    ];

    return AdaptiveTextSelectionToolbar.buttonItems(
      anchors: TextSelectionToolbarAnchors(primaryAnchor: primaryAnchor),
      buttonItems: items,
    );
  }

  Future<void> _pasteFromClipboard() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text != null && text.isNotEmpty) {
      controller.replaceSelection(text);
    }
  }

  void _onHandleDragStart({required bool isStart, required Offset globalPos}) {
    _draggingStartHandle = isStart;
    _draggingEndHandle = !isStart;
    _lastDragGlobalPosition = globalPos;
    _overlay?.hideToolbar();
  }

  void _onHandleDragUpdate({required bool isStart, required Offset globalPos}) {
    _lastDragGlobalPosition = globalPos;
    dragHandleTo(isStartHandle: isStart, globalPosition: globalPos);
  }

  void _onHandleDragEnd() {
    _draggingStartHandle = false;
    _draggingEndHandle = false;
    _lastDragGlobalPosition = null;
    _stopEdgeAutoScroll();
  }

  void _updateEdgeAutoScroll(Offset globalPosition) {
    final box = _viewportBox();
    if (box == null || !scrollController.hasClients) {
      _stopEdgeAutoScroll();
      return;
    }
    final top = box.localToGlobal(Offset.zero).dy;
    final bottom = top + box.size.height;
    const edgeThreshold = 56.0;

    if (globalPosition.dy < top + edgeThreshold) {
      _autoScrollVelocity = -14.0;
    } else if (globalPosition.dy > bottom - edgeThreshold) {
      _autoScrollVelocity = 14.0;
    } else {
      _stopEdgeAutoScroll();
      return;
    }

    _edgeAutoScrollTimer ??= Timer.periodic(
      const Duration(milliseconds: 16),
      (_) {
        if (!scrollController.hasClients || _autoScrollVelocity == 0) {
          _stopEdgeAutoScroll();
          return;
        }
        final pos = scrollController.position;
        final next = (pos.pixels + _autoScrollVelocity).clamp(
          pos.minScrollExtent,
          pos.maxScrollExtent,
        );
        if (next != pos.pixels) {
          scrollController.jumpTo(next);
          if (_lastDragGlobalPosition != null) {
            final hit = registry.hitTestDocumentGlobal(
              _lastDragGlobalPosition!,
              controller.document,
            );
            if (hit != null) {
              final (start, end) = controller.document.orderedEndpoints();
              controller.setSelection(
                _draggingStartHandle
                    ? DocSelection(anchor: end, focus: hit)
                    : DocSelection(anchor: start, focus: hit),
              );
            }
          }
        }
      },
    );
  }

  void _stopEdgeAutoScroll() {
    _autoScrollVelocity = 0.0;
    _edgeAutoScrollTimer?.cancel();
    _edgeAutoScrollTimer = null;
  }

  RenderBox? _viewportBox() {
    final ro = viewportKey.currentContext?.findRenderObject();
    return ro is RenderBox && ro.attached && ro.hasSize ? ro : null;
  }
}
