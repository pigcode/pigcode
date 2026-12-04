import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

/// Leading marker byte distinguishing a 9-byte fragmented frame from raw UTF-8 JSON.
const int fragmentMarker = ProtocolConstants.fragmentMarker;

/// Maximum unsigned 32-bit length representable in the 9-byte fragment header.
const int _maxUint32 = 0xffffffff;

/// Error categories raised during 64 KiB frame encoding or reassembly.
enum FramingErrorCode {
  emptyMessage,
  messageTooLarge,
  invalidSingleFramePrefix,
  emptyFrame,
  frameTooLarge,
  malformedFragmentHeader,
  invalidTotalLength,
  fragmentOutOfBounds,
  unexpectedOffset,
  interleavedFrame,
  interleavedFragment,
  invalidJson,
}

/// Exception thrown on framing encoding or reassembly protocol violations.
final class FramingException implements Exception {
  const FramingException(this.code, this.message, [this.cause]);

  final FramingErrorCode code;
  final String message;
  final Object? cause;

  @override
  String toString() => 'FramingException(${code.name}: $message)';
}

/// Returns the canonical maximum reassembled logical message size for [role].
int maxMessageBytesForRole(DeviceRole role) => switch (role) {
  DeviceRole.desktop => ProtocolConstants.desktopMaxMessageBytes,
  DeviceRole.mobile ||
  DeviceRole.unknown => ProtocolConstants.mobileMaxMessageBytes,
};

/// Encodes a logical message into one raw plaintext frame (`<= 65_519 B`) or a
/// sequence of 9-byte-prefixed fragment frames:
/// `[0x00] || u32_be(total_length) || u32_be(offset) || chunk(1..=65_510 B)`.
List<Uint8List> encodeFrames(
  List<int> payload, {
  int maxMessageBytes = ProtocolConstants.mobileMaxMessageBytes,
}) {
  if (payload.isEmpty) {
    throw const FramingException(
      FramingErrorCode.emptyMessage,
      'Message payload must not be empty.',
    );
  }
  if (payload.length > maxMessageBytes || payload.length > _maxUint32) {
    throw FramingException(
      FramingErrorCode.messageTooLarge,
      'Message length ${payload.length} exceeds maximum allowed $maxMessageBytes bytes.',
    );
  }

  if (payload.length <= ProtocolConstants.maxNoisePlaintextBytes) {
    if (payload[0] == fragmentMarker) {
      throw const FramingException(
        FramingErrorCode.invalidSingleFramePrefix,
        'Single-frame plaintext must not start with 0x00 fragment marker.',
      );
    }
    return <Uint8List>[Uint8List.fromList(payload)];
  }

  final totalLength = payload.length;
  final frames = <Uint8List>[];
  var offset = 0;
  while (offset < totalLength) {
    final remaining = totalLength - offset;
    final chunkLen = remaining > ProtocolConstants.maxFragmentChunkBytes
        ? ProtocolConstants.maxFragmentChunkBytes
        : remaining;
    final frame = Uint8List(ProtocolConstants.fragmentHeaderBytes + chunkLen);
    frame[0] = fragmentMarker;
    final header = ByteData.sublistView(
      frame,
      0,
      ProtocolConstants.fragmentHeaderBytes,
    );
    header.setUint32(1, totalLength, Endian.big);
    header.setUint32(5, offset, Endian.big);
    frame.setRange(
      ProtocolConstants.fragmentHeaderBytes,
      ProtocolConstants.fragmentHeaderBytes + chunkLen,
      payload,
      offset,
    );
    frames.add(frame);
    offset += chunkLen;
  }
  return frames;
}

/// Encodes a logical message enforcing the canonical size limit for [role].
List<Uint8List> encodeFramesForRole(List<int> payload, DeviceRole role) {
  return encodeFrames(payload, maxMessageBytes: maxMessageBytesForRole(role));
}

/// Serializes [value] as compact UTF-8 JSON and splits it into plaintext frames.
List<Uint8List> encodeJsonFrames(
  Object? value, {
  int maxMessageBytes = ProtocolConstants.mobileMaxMessageBytes,
}) {
  try {
    final bytes = utf8.encode(jsonEncode(value));
    return encodeFrames(bytes, maxMessageBytes: maxMessageBytes);
  } on FramingException {
    rethrow;
  } catch (err) {
    throw FramingException(
      FramingErrorCode.invalidJson,
      'Failed to serialize JSON message for framing: $err',
      err,
    );
  }
}

/// Serializes [value] as compact UTF-8 JSON and splits it into plaintext frames for [role].
List<Uint8List> encodeJsonFramesForRole(Object? value, DeviceRole role) {
  return encodeJsonFrames(value, maxMessageBytes: maxMessageBytesForRole(role));
}

final class _FragmentBuffer {
  _FragmentBuffer(this.totalLength);

  final int totalLength;
  final BytesBuilder _builder = BytesBuilder(copy: false);
  int receivedLength = 0;

  void addChunk(Uint8List chunk) {
    _builder.add(chunk);
    receivedLength += chunk.length;
  }

  Uint8List takeBytes() => _builder.takeBytes();
}

/// Stateful, non-interleaving reassembler for incoming Noise plaintext frames.
///
/// Memory is allocated strictly as chunks arrive (never pre-allocating
/// `total_length` from an unverified first fragment), preventing first-fragment OOM.
final class FrameReassembler {
  FrameReassembler({
    this.maxMessageBytes = ProtocolConstants.mobileMaxMessageBytes,
  });

  /// Creates a reassembler using the canonical limit for [role] (`16 MiB` Mobile & Desktop,
  /// with lazy chunk-by-chunk allocation so large frames never pre-allocate `total_length`).
  factory FrameReassembler.forRole(DeviceRole role) {
    return FrameReassembler(maxMessageBytes: maxMessageBytesForRole(role));
  }

  /// Maximum logical reassembled message size accepted by this reassembler.
  final int maxMessageBytes;

  _FragmentBuffer? _inProgress;

  /// Returns `true` when waiting for additional fragments of an in-flight message.
  bool get isInProgress => _inProgress != null;

  /// Clears any in-progress fragment state.
  void reset() {
    _inProgress = null;
  }

  /// Feeds one decrypted Noise plaintext frame into the reassembler.
  ///
  /// Returns the completed logical message bytes once ready, or `null` when more
  /// fragments are required. On any protocol error, in-progress state is cleared
  /// and callers must close the connection.
  Uint8List? pushFrame(List<int> frame) {
    try {
      return _pushFrameInner(frame);
    } catch (_) {
      _inProgress = null;
      rethrow;
    }
  }

  Uint8List? _pushFrameInner(List<int> frame) {
    if (frame.isEmpty) {
      throw const FramingException(
        FramingErrorCode.emptyFrame,
        'Incoming Noise frame must not be empty.',
      );
    }
    if (frame.length > ProtocolConstants.maxNoisePlaintextBytes) {
      throw FramingException(
        FramingErrorCode.frameTooLarge,
        'Incoming Noise frame length ${frame.length} exceeds max plaintext ${ProtocolConstants.maxNoisePlaintextBytes} bytes.',
      );
    }

    if (frame[0] != fragmentMarker) {
      if (_inProgress != null) {
        throw const FramingException(
          FramingErrorCode.interleavedFrame,
          'Interleaved non-fragment frame received while fragment reassembly is in progress.',
        );
      }
      if (frame.length > maxMessageBytes) {
        throw FramingException(
          FramingErrorCode.messageTooLarge,
          'Single frame length ${frame.length} exceeds max message limit $maxMessageBytes bytes.',
        );
      }
      return Uint8List.fromList(frame);
    }

    if (frame.length <= ProtocolConstants.fragmentHeaderBytes) {
      throw FramingException(
        FramingErrorCode.malformedFragmentHeader,
        'Fragment frame too short: expected > ${ProtocolConstants.fragmentHeaderBytes} bytes, got ${frame.length}.',
      );
    }

    final frameBytes = frame is Uint8List ? frame : Uint8List.fromList(frame);
    final header = ByteData.sublistView(
      frameBytes,
      0,
      ProtocolConstants.fragmentHeaderBytes,
    );
    final totalLength = header.getUint32(1, Endian.big);
    final offset = header.getUint32(5, Endian.big);
    final chunkLen = frameBytes.length - ProtocolConstants.fragmentHeaderBytes;

    if (totalLength == 0 || totalLength > maxMessageBytes) {
      throw FramingException(
        FramingErrorCode.invalidTotalLength,
        'Fragment total_length $totalLength outside valid range 1..=$maxMessageBytes.',
      );
    }

    if (offset > totalLength || chunkLen > totalLength - offset) {
      throw FramingException(
        FramingErrorCode.fragmentOutOfBounds,
        'Fragment slice [$offset..+$chunkLen] exceeds total_length $totalLength.',
      );
    }

    // Copy only the actual chunk bytes received (never pre-allocating totalLength).
    final chunk = Uint8List.fromList(
      Uint8List.sublistView(frameBytes, ProtocolConstants.fragmentHeaderBytes),
    );

    final state = _inProgress;
    if (state == null) {
      if (offset != 0) {
        throw FramingException(
          FramingErrorCode.unexpectedOffset,
          'Unexpected initial fragment offset: expected 0, got $offset.',
        );
      }
      if (chunk.length == totalLength) {
        return chunk;
      }
      final buffer = _FragmentBuffer(totalLength)..addChunk(chunk);
      _inProgress = buffer;
      return null;
    }

    if (totalLength != state.totalLength) {
      throw FramingException(
        FramingErrorCode.interleavedFragment,
        'Interleaved fragment stream: expected total_length ${state.totalLength}, got $totalLength.',
      );
    }
    final expectedOffset = state.receivedLength;
    if (offset != expectedOffset) {
      throw FramingException(
        FramingErrorCode.unexpectedOffset,
        'Unexpected fragment offset: expected $expectedOffset, got $offset.',
      );
    }

    state.addChunk(chunk);
    if (state.receivedLength == state.totalLength) {
      _inProgress = null;
      return state.takeBytes();
    }
    return null;
  }
}
