import 'dart:typed_data';

import 'package:image_picker/image_picker.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// Maximum number of images attachable to a single Mobile message.
const int mobileMaxComposerAttachments = 4;

/// Source for picking Mobile image attachments.
enum ImageAttachmentPickSource { gallery, camera }

/// Raw image selected by the user prior to size validation and upload.
final class PickedImageAttachment {
  const PickedImageAttachment({
    required this.bytes,
    required this.fileName,
    this.mimeType,
  });

  final Uint8List bytes;
  final String fileName;
  final String? mimeType;
}

/// Staged composer attachment tracking upload progress and local preview bytes.
final class StagedImageAttachment {
  const StagedImageAttachment({
    required this.localId,
    required this.fileName,
    required this.previewBytes,
    this.attachment,
    this.mimeType,
    this.sessionId,
    this.isUploading = false,
    this.errorMessage,
  });

  final String localId;
  final String fileName;
  final Uint8List previewBytes;
  final ImageAttachmentRef? attachment;
  final String? mimeType;
  final int? sessionId;
  final bool isUploading;
  final String? errorMessage;

  bool get isUploaded => attachment != null && !isUploading;

  StagedImageAttachment copyWith({
    ImageAttachmentRef? attachment,
    bool? isUploading,
    String? errorMessage,
    bool clearError = false,
  }) {
    return StagedImageAttachment(
      localId: localId,
      mimeType: mimeType,
      sessionId: sessionId,
      fileName: fileName,
      previewBytes: previewBytes,
      attachment: attachment ?? this.attachment,
      isUploading: isUploading ?? this.isUploading,
      errorMessage: clearError ? null : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Validates that [byteLength] fits within [ProtocolConstants.mobileMaxImageBytes]
/// (5 MiB) and returns a Chinese error string when exceeded.
String? validateMobileImageSize(int byteLength) {
  if (byteLength <= 0) {
    return '所选图片内容为空，请重新选择。';
  }
  if (byteLength > ProtocolConstants.mobileMaxImageBytes) {
    final maxMb = (ProtocolConstants.mobileMaxImageBytes / (1024 * 1024))
        .toStringAsFixed(0);
    return '单张图片大小不能超过 $maxMb MB。';
  }
  return null;
}

/// Infers an image MIME type from [explicitMime] or filename extension.
String? inferImageMimeType(String fileName, {String? explicitMime}) {
  final trimmed = explicitMime?.trim().toLowerCase();
  if (trimmed != null && trimmed.startsWith('image/')) {
    return trimmed;
  }
  final lower = fileName.trim().toLowerCase();
  if (lower.endsWith('.png')) {
    return 'image/png';
  }
  if (lower.endsWith('.jpg') || lower.endsWith('.jpeg')) {
    return 'image/jpeg';
  }
  if (lower.endsWith('.webp')) {
    return 'image/webp';
  }
  if (lower.endsWith('.gif')) {
    return 'image/gif';
  }
  return null;
}

/// Injectable platform image picker boundary so widget and state tests can run
/// deterministically without platform channels.
abstract interface class ImageAttachmentPicker {
  Future<List<PickedImageAttachment>> pickImages({
    required ImageAttachmentPickSource source,
    required int maxRemaining,
  });
}

/// Production [ImageAttachmentPicker] backed by Flutter's `image_picker` plugin.
final class PlatformImageAttachmentPicker implements ImageAttachmentPicker {
  PlatformImageAttachmentPicker({ImagePicker? picker})
    : _picker = picker ?? ImagePicker();

  final ImagePicker _picker;

  @override
  Future<List<PickedImageAttachment>> pickImages({
    required ImageAttachmentPickSource source,
    required int maxRemaining,
  }) async {
    if (maxRemaining <= 0) {
      return const <PickedImageAttachment>[];
    }

    final List<XFile> picked;
    if (source == ImageAttachmentPickSource.camera) {
      final file = await _picker.pickImage(source: ImageSource.camera);
      picked = file == null ? const <XFile>[] : <XFile>[file];
    } else if (maxRemaining == 1) {
      final file = await _picker.pickImage(source: ImageSource.gallery);
      picked = file == null ? const <XFile>[] : <XFile>[file];
    } else {
      picked = await _picker.pickMultiImage(limit: maxRemaining);
    }

    final results = <PickedImageAttachment>[];
    for (final file in picked.take(maxRemaining)) {
      final bytes = await file.readAsBytes();
      final rawName = file.name.trim().isNotEmpty ? file.name.trim() : 'image';
      results.add(
        PickedImageAttachment(
          bytes: bytes,
          fileName: rawName,
          mimeType: inferImageMimeType(rawName, explicitMime: file.mimeType),
        ),
      );
    }
    return results;
  }
}
