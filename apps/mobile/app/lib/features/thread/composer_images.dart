import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../core/formatters.dart';
import '../../core/image_attachment_picker.dart';
import '../../state/providers.dart';
import 'attachment_widgets.dart';

/// New threads have connection-scoped staging IDs. Existing threads own their
/// attachments, so a reconnect only needs to resume unfinished uploads there.
mixin ComposerImages<W extends ConsumerStatefulWidget> on ConsumerState<W> {
  ThreadId? get imageThreadId;
  late final HostId? composerHost;
  final stagedImages = <StagedImageAttachment>[];
  String? imageError;
  int _nextImage = 0;
  bool _picking = false;

  @override
  void initState() {
    super.initState();
    composerHost = ref.read(connectionProvider).activeHostId;
  }

  bool get targetReady {
    final connection = ref.read(connectionProvider);
    return connection.isReady &&
        connection.activeHostId == composerHost &&
        composerHost != null &&
        (imageThreadId == null ||
            ref.read(threadProvider).threadId == imageThreadId);
  }

  /// A null result blocks the *entire* message. Never silently strip an
  /// unfinished or failed image from a prompt that may refer to it.
  List<AttachmentId>? get readyImageIds {
    if (!targetReady || _picking) return null;
    final session = ref.read(connectionProvider).rpcSessionId;
    final ids = <AttachmentId>[];
    for (final image in stagedImages) {
      if (!image.isUploaded ||
          (imageThreadId == null && image.sessionId != session)) {
        return null;
      }
      ids.add(image.attachment!.id);
    }
    return ids;
  }

  void watchImageConnection() {
    ref.listen(
      connectionProvider.select(
        (s) => (s.activeHostId, s.rpcSessionId, s.isReady),
      ),
      (_, next) {
        if (!next.$3 || next.$1 != composerHost || stagedImages.isEmpty) return;
        // The provider changes before the frame. Recheck after listeners have
        // run, in case the page was popped or selected host changed again.
        scheduleMicrotask(() {
          if (!mounted ||
              !targetReady ||
              ref.read(connectionProvider).rpcSessionId != next.$2) {
            return;
          }
          for (final image in stagedImages.toList()) {
            if (image.sessionId == next.$2 ||
                (imageThreadId != null && image.isUploaded)) {
              continue;
            }
            unawaited(_upload(image));
          }
        });
      },
    );
  }

  Future<void> pickImages() async {
    if (!targetReady || _picking) return;
    final remaining = mobileMaxComposerAttachments - stagedImages.length;
    if (remaining <= 0) return;
    setState(() => _picking = true);
    try {
      final source = await showImageSourceSheet(context);
      if (source == null || !mounted || !targetReady) return;
      final picked = await ref
          .read(imageAttachmentPickerProvider)
          .pickImages(source: source, maxRemaining: remaining);
      if (!mounted || picked.isEmpty || !targetReady) return;
      imageError = null;
      for (final item in picked.take(remaining)) {
        final error = validateMobileImageSize(item.bytes.length);
        if (error != null) {
          imageError = error;
          continue;
        }
        final prefix = imageThreadId == null ? 'new-att' : 'att';
        final image = StagedImageAttachment(
          localId: '$prefix-${++_nextImage}',
          fileName: item.fileName,
          previewBytes: item.bytes,
          mimeType: item.mimeType,
        );
        stagedImages.add(image);
        unawaited(_upload(image));
      }
    } catch (err) {
      if (mounted) imageError = '选择图片失败：${describeError(err)}';
    } finally {
      if (mounted) setState(() => _picking = false);
    }
  }

  void retryImage(String localId) {
    if (!targetReady) return;
    final index = stagedImages.indexWhere((image) => image.localId == localId);
    if (index >= 0 && stagedImages[index].errorMessage != null) {
      unawaited(_upload(stagedImages[index]));
    }
  }

  Future<void> _upload(StagedImageAttachment image) async {
    final index = stagedImages.indexOf(image);
    if (index < 0 || !targetReady) return;
    final connection = ref.read(connectionProvider);
    final threadId = imageThreadId;
    final pending = StagedImageAttachment(
      localId: image.localId,
      fileName: image.fileName,
      previewBytes: image.previewBytes,
      mimeType: image.mimeType,
      sessionId: connection.rpcSessionId,
      isUploading: true,
    );
    setState(() {
      stagedImages[index] = pending;
      _clearResolvedError();
    });

    int currentIndex() {
      if (!mounted ||
          !targetReady ||
          imageThreadId != threadId ||
          ref.read(connectionProvider).rpcSessionId != pending.sessionId) {
        return -1;
      }
      // Each attempt gets a fresh object. A late response cannot replace
      // another attempt, restore a removed image or seed a different host.
      return stagedImages.indexOf(pending);
    }

    try {
      final upload = threadId == null
          ? ref.read(sidebarProvider.notifier).uploadAttachment
          : ref.read(threadProvider.notifier).uploadAttachment;
      final attachment = await upload(
        bytes: image.previewBytes,
        fileName: image.fileName,
        mimeType: image.mimeType,
      );
      final current = currentIndex();
      if (current < 0) return;
      if (threadId == null) {
        ref
            .read(threadProvider.notifier)
            .seedAttachmentBytes(attachment.id, image.previewBytes);
      }
      setState(() {
        stagedImages[current] = pending.copyWith(
          attachment: attachment,
          isUploading: false,
        );
      });
    } catch (err) {
      final current = currentIndex();
      if (current < 0) return;
      final message = describeError(err);
      setState(() {
        stagedImages[current] = pending.copyWith(
          isUploading: false,
          errorMessage: message,
        );
        imageError = '图片未上传。点按图片重试，或移除后发送。';
      });
    }
  }

  void removeImage(String localId) {
    setState(() {
      stagedImages.removeWhere((item) => item.localId == localId);
      _clearResolvedError();
    });
  }

  void _clearResolvedError() {
    if (stagedImages.every((item) => item.errorMessage == null)) {
      imageError = null;
    }
  }
}
