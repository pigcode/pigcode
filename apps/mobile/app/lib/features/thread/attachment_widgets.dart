import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/image_attachment_picker.dart';
import '../../state/thread.dart';

/// Flat hairline bottom sheet letting the user choose between photo gallery and
/// camera when attaching images.
Future<ImageAttachmentPickSource?> showImageSourceSheet(BuildContext context) {
  final c = PigcodeColors.of(context);
  return showModalBottomSheet<ImageAttachmentPickSource>(
    context: context,
    useSafeArea: true,
    builder: (sheetContext) => Container(
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: const BorderRadius.vertical(top: Radius.circular(20)),
      ),
      child: SafeArea(
        top: false,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            const SizedBox(height: 10),
            Center(
              child: Container(
                width: 36,
                height: 4,
                decoration: BoxDecoration(
                  color: c.controlBorder,
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 10),
              child: Text(
                '添加图片附件',
                style: TextStyle(
                  fontSize: 15.5,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
            ),
            const PigcodeHairline(),
            InkWell(
              key: const ValueKey<String>('image-source-gallery'),
              onTap: () => Navigator.of(
                sheetContext,
              ).pop(ImageAttachmentPickSource.gallery),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 14,
                ),
                child: Row(
                  children: <Widget>[
                    Icon(
                      Icons.photo_library_outlined,
                      size: 20,
                      color: c.textPrimary,
                    ),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Text(
                            '从相册选择',
                            style: TextStyle(
                              fontSize: 14.5,
                              fontWeight: FontWeight.w500,
                              color: c.textPrimary,
                            ),
                          ),
                          const SizedBox(height: 2),
                          Text(
                            '支持 PNG / JPEG / WebP / GIF，单张不超过 5 MB',
                            style: TextStyle(fontSize: 12, color: c.textMuted),
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
              ),
            ),
            const PigcodeHairline(indent: 16, endIndent: 16),
            InkWell(
              key: const ValueKey<String>('image-source-camera'),
              onTap: () => Navigator.of(
                sheetContext,
              ).pop(ImageAttachmentPickSource.camera),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 14,
                ),
                child: Row(
                  children: <Widget>[
                    Icon(
                      Icons.photo_camera_outlined,
                      size: 20,
                      color: c.textPrimary,
                    ),
                    const SizedBox(width: 12),
                    Text(
                      '拍照上传',
                      style: TextStyle(
                        fontSize: 14.5,
                        fontWeight: FontWeight.w500,
                        color: c.textPrimary,
                      ),
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    ),
  );
}

/// Horizontal thumbnail strip displaying staged composer image attachments with
/// upload progress indicators and per-image `×` remove buttons.
class StagedAttachmentStrip extends StatelessWidget {
  const StagedAttachmentStrip({
    super.key,
    required this.attachments,
    required this.onRemove,
    required this.onRetry,
    this.padding = const EdgeInsets.fromLTRB(14, 6, 14, 2),
  });

  final List<StagedImageAttachment> attachments;
  final void Function(String localId)? onRemove;
  final void Function(String localId)? onRetry;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    if (attachments.isEmpty) {
      return const SizedBox.shrink();
    }
    final c = PigcodeColors.of(context);
    return SizedBox(
      height: 74,
      child: ListView.separated(
        key: const ValueKey<String>('staged-attachment-strip'),
        scrollDirection: Axis.horizontal,
        padding: padding,
        itemCount: attachments.length,
        separatorBuilder: (_, _) => const SizedBox(width: 8),
        itemBuilder: (context, index) {
          final item = attachments[index];
          return SizedBox(
            width: 70,
            child: Stack(
              children: <Widget>[
                Align(
                  alignment: Alignment.bottomLeft,
                  child: Container(
                    key: ValueKey<String>('staged-attachment-${item.localId}'),
                    width: 60,
                    height: 60,
                    decoration: BoxDecoration(
                      color: c.field,
                      borderRadius: BorderRadius.circular(12),
                      border: Border.all(
                        color: item.errorMessage != null
                            ? c.dangerBorder
                            : c.hairline,
                        width: 0.5,
                      ),
                    ),
                    clipBehavior: Clip.antiAlias,
                    child: Stack(
                      fit: StackFit.expand,
                      children: <Widget>[
                        Image.memory(
                          item.previewBytes,
                          fit: BoxFit.cover,
                          errorBuilder: (_, _, _) => Center(
                            child: Icon(
                              Icons.image_outlined,
                              size: 22,
                              color: c.textMuted,
                            ),
                          ),
                        ),
                        if (item.isUploading)
                          ColoredBox(
                            color: Colors.black.withValues(alpha: 0.42),
                            child: const Center(
                              child: SizedBox(
                                width: 18,
                                height: 18,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                  color: Colors.white,
                                ),
                              ),
                            ),
                          )
                        else if (item.errorMessage != null)
                          Semantics(
                            label: '重试上传 ${item.fileName}',
                            button: true,
                            child: GestureDetector(
                              key: ValueKey<String>(
                                'staged-attachment-retry-${item.localId}',
                              ),
                              onTap: onRetry == null
                                  ? null
                                  : () => onRetry!(item.localId),
                              child: const ColoredBox(
                                color: Colors.black54,
                                child: Center(
                                  child: Icon(
                                    Icons.refresh_rounded,
                                    size: 24,
                                    color: Colors.white,
                                  ),
                                ),
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                ),
                if (onRemove != null)
                  Positioned(
                    top: 0,
                    right: 0,
                    child: Semantics(
                      button: true,
                      label: '移除图片 ${item.fileName}',
                      child: GestureDetector(
                        key: ValueKey<String>(
                          'staged-attachment-remove-${item.localId}',
                        ),
                        onTap: () => onRemove!(item.localId),
                        behavior: HitTestBehavior.opaque,
                        child: SizedBox.square(
                          dimension: 30,
                          child: Center(
                            child: Container(
                              width: 20,
                              height: 20,
                              decoration: BoxDecoration(
                                color: c.primaryBg,
                                shape: BoxShape.circle,
                                border: Border.all(color: c.canvas, width: 1.5),
                              ),
                              child: Icon(
                                Icons.close_rounded,
                                size: 12,
                                color: c.primaryFg,
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          );
        },
      ),
    );
  }
}

/// Lazy-loaded rounded image attachment thumbnail rendered inside user bubbles.
class UserAttachmentThumbnail extends StatefulWidget {
  const UserAttachmentThumbnail({
    super.key,
    required this.attachment,
    required this.cacheEntry,
    required this.single,
    this.onLoad,
  });

  final ImageAttachmentRef attachment;
  final CachedAttachmentEntry? cacheEntry;
  final bool single;
  final void Function(AttachmentId id, {bool forceRetry})? onLoad;

  @override
  State<UserAttachmentThumbnail> createState() =>
      _UserAttachmentThumbnailState();
}

class _UserAttachmentThumbnailState extends State<UserAttachmentThumbnail> {
  @override
  void initState() {
    super.initState();
    _ensureLoaded();
  }

  @override
  void didUpdateWidget(covariant UserAttachmentThumbnail oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.attachment.id != widget.attachment.id ||
        (oldWidget.cacheEntry != null && widget.cacheEntry == null)) {
      _ensureLoaded();
    }
  }

  void _ensureLoaded() {
    if (widget.cacheEntry == null && widget.onLoad != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && widget.cacheEntry == null) {
          widget.onLoad?.call(widget.attachment.id);
        }
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final entry = widget.cacheEntry;
    final width = widget.single ? 200.0 : 112.0;
    final height = widget.single ? 150.0 : 112.0;

    if (entry != null &&
        entry.status == AttachmentLoadStatus.loaded &&
        entry.bytes != null) {
      return GestureDetector(
        key: ValueKey<String>('user-attachment-thumb-${widget.attachment.id}'),
        onTap: () {
          unawaited(
            showImageAttachmentLightbox(
              context,
              attachment: widget.attachment,
              bytes: entry.bytes!,
            ),
          );
        },
        child: Container(
          width: width,
          height: height,
          decoration: BoxDecoration(
            color: c.codeInset,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: c.hairline, width: 0.5),
          ),
          clipBehavior: Clip.antiAlias,
          child: Image.memory(
            entry.bytes!,
            fit: BoxFit.cover,
            gaplessPlayback: true,
            errorBuilder: (_, _, _) => _buildFallbackBox(
              c,
              icon: Icons.broken_image_outlined,
              label: widget.attachment.fileName,
            ),
          ),
        ),
      );
    }

    if (entry != null && entry.status == AttachmentLoadStatus.error) {
      return InkWell(
        key: ValueKey<String>('user-attachment-retry-${widget.attachment.id}'),
        onTap: () =>
            widget.onLoad?.call(widget.attachment.id, forceRetry: true),
        borderRadius: BorderRadius.circular(12),
        child: Container(
          width: width,
          height: height,
          padding: const EdgeInsets.all(10),
          decoration: BoxDecoration(
            color: c.codeInset,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: c.dangerBorder, width: 0.5),
          ),
          child: Column(
            mainAxisAlignment: MainAxisAlignment.center,
            children: <Widget>[
              Icon(Icons.refresh_rounded, size: 18, color: c.danger),
              const SizedBox(height: 6),
              Text(
                '加载失败，点击重试',
                textAlign: TextAlign.center,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 11.5, color: c.textSecondary),
              ),
            ],
          ),
        ),
      );
    }

    return Container(
      key: ValueKey<String>('user-attachment-loading-${widget.attachment.id}'),
      width: width,
      height: height,
      decoration: BoxDecoration(
        color: c.codeInset,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: c.hairline, width: 0.5),
      ),
      child: Center(
        child: SizedBox(
          width: 18,
          height: 18,
          child: CircularProgressIndicator(
            strokeWidth: 1.8,
            color: c.textMuted,
          ),
        ),
      ),
    );
  }

  Widget _buildFallbackBox(
    PigcodeColors c, {
    required IconData icon,
    required String label,
  }) {
    return Padding(
      padding: const EdgeInsets.all(10),
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: <Widget>[
          Icon(icon, size: 20, color: c.textMuted),
          const SizedBox(height: 4),
          Text(
            label,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: TextStyle(fontSize: 11, color: c.textMuted),
          ),
        ],
      ),
    );
  }
}

/// Opens a dark full-screen pinch-to-zoom lightbox for an image attachment.
Future<void> showImageAttachmentLightbox(
  BuildContext context, {
  required ImageAttachmentRef attachment,
  required Uint8List bytes,
}) {
  final hasDimensions =
      attachment.width != null &&
      attachment.width! > 0 &&
      attachment.height != null &&
      attachment.height! > 0;
  final metaParts = <String>[
    if (hasDimensions) '${attachment.width} × ${attachment.height}',
    _formatBytes(attachment.sizeBytes),
  ];

  return Navigator.of(context).push<void>(
    PageRouteBuilder<void>(
      opaque: true,
      pageBuilder: (routeContext, _, _) => Scaffold(
        key: const ValueKey<String>('image-attachment-lightbox'),
        backgroundColor: const Color(0xFF0E0E10),
        appBar: AppBar(
          backgroundColor: const Color(0xFF0E0E10),
          foregroundColor: Colors.white,
          surfaceTintColor: Colors.transparent,
          elevation: 0,
          scrolledUnderElevation: 0,
          leading: IconButton(
            key: const ValueKey<String>('image-lightbox-close'),
            tooltip: '关闭预览',
            onPressed: () => Navigator.of(routeContext).pop(),
            icon: const Icon(Icons.close_rounded, color: Colors.white),
          ),
          title: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                attachment.fileName,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontSize: 14.5,
                  fontWeight: FontWeight.w500,
                  color: Colors.white,
                ),
              ),
              if (metaParts.isNotEmpty)
                Text(
                  metaParts.join(' · '),
                  style: const TextStyle(
                    fontSize: 11.5,
                    color: Color(0xFFA1A1AA),
                  ),
                ),
            ],
          ),
        ),
        body: Center(
          child: InteractiveViewer(
            key: const ValueKey<String>('image-lightbox-viewer'),
            minScale: 0.8,
            maxScale: 5.0,
            child: Image.memory(
              bytes,
              fit: BoxFit.contain,
              errorBuilder: (_, _, _) => const Icon(
                Icons.broken_image_outlined,
                size: 40,
                color: Color(0xFFA1A1AA),
              ),
            ),
          ),
        ),
      ),
    ),
  );
}

String _formatBytes(int bytes) {
  if (bytes < 1024) {
    return '$bytes B';
  }
  if (bytes < 1024 * 1024) {
    return '${(bytes / 1024).toStringAsFixed(1)} KB';
  }
  return '${(bytes / (1024 * 1024)).toStringAsFixed(2)} MB';
}
