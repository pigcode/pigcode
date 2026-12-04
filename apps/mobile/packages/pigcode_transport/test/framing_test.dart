import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:test/test.dart';

void main() {
  group('Bidirectional 9B 64 KiB framing', () {
    test('exact 65519 B payload uses a single unprefixed frame', () {
      final payload =
          Uint8List.fromList(
              List<int>.filled(ProtocolConstants.maxNoisePlaintextBytes, 0x78),
            )
            ..[0] =
                0x7b // '{'
            ..[ProtocolConstants.maxNoisePlaintextBytes - 1] = 0x7d; // '}'

      final frames = encodeFramesForRole(payload, DeviceRole.mobile);
      expect(frames, hasLength(1));
      expect(
        frames[0].length,
        equals(ProtocolConstants.maxNoisePlaintextBytes),
      );
      expect(frames[0][0], isNot(equals(fragmentMarker)));

      final reassembler = FrameReassembler.forRole(DeviceRole.mobile);
      final decoded = reassembler.pushFrame(frames[0]);
      expect(decoded, equals(payload));
      expect(reassembler.isInProgress, isFalse);
    });

    test(
      '65520 B payload fragments at 65510 B chunk boundary with exact 9B headers',
      () {
        const len = ProtocolConstants.maxNoisePlaintextBytes + 1; // 65520
        final payload = Uint8List.fromList(List<int>.filled(len, 0x61))
          ..[0] = 0x7b
          ..[len - 1] = 0x7d;

        final frames = encodeFramesForRole(payload, DeviceRole.mobile);
        expect(frames, hasLength(2));

        // Frame 0: 9B header + 65510B chunk = 65519B exact plaintext ceiling.
        expect(
          frames[0].length,
          equals(ProtocolConstants.maxNoisePlaintextBytes),
        );
        expect(frames[0][0], equals(fragmentMarker));
        final h0 = ByteData.sublistView(frames[0], 0, 9);
        expect(h0.getUint32(1, Endian.big), equals(len));
        expect(h0.getUint32(5, Endian.big), equals(0));

        // Frame 1: 9B header + 10B remaining chunk = 19B.
        expect(
          frames[1].length,
          equals(ProtocolConstants.fragmentHeaderBytes + 10),
        );
        expect(frames[1][0], equals(fragmentMarker));
        final h1 = ByteData.sublistView(frames[1], 0, 9);
        expect(h1.getUint32(1, Endian.big), equals(len));
        expect(
          h1.getUint32(5, Endian.big),
          equals(ProtocolConstants.maxFragmentChunkBytes),
        );

        final reassembler = FrameReassembler.forRole(DeviceRole.mobile);
        expect(reassembler.pushFrame(frames[0]), isNull);
        expect(reassembler.isInProgress, isTrue);
        final decoded = reassembler.pushFrame(frames[1]);
        expect(decoded, equals(payload));
        expect(reassembler.isInProgress, isFalse);
      },
    );

    test('enforces Mobile (16 MiB) and Desktop (16 MiB) role limits', () {
      expect(
        ProtocolConstants.mobileMaxMessageBytes,
        equals(16 * 1024 * 1024),
      );
      expect(
        ProtocolConstants.desktopMaxMessageBytes,
        equals(16 * 1024 * 1024),
      );

      // Roundtrip a ~7 MiB Mobile payload (large enough for a 5 MiB base64 image upload).
      final mobileLarge = Uint8List.fromList(
        List<int>.filled(7 * 1024 * 1024, 0x6d),
      );
      final mobileFrames = encodeFramesForRole(mobileLarge, DeviceRole.mobile);
      expect(mobileFrames.length, greaterThan(100));

      final mobileRx = FrameReassembler.forRole(DeviceRole.mobile);
      Uint8List? out;
      for (final frame in mobileFrames) {
        out = mobileRx.pushFrame(frame);
      }
      expect(out, equals(mobileLarge));

      // Payloads exceeding 16 MiB must be rejected on encode for both roles.
      final overLimit = Uint8List(ProtocolConstants.mobileMaxMessageBytes + 1);
      expect(
        () => encodeFramesForRole(overLimit, DeviceRole.mobile),
        throwsA(
          isA<FramingException>().having(
            (e) => e.code,
            'code',
            FramingErrorCode.messageTooLarge,
          ),
        ),
      );
      expect(
        () => encodeFramesForRole(overLimit, DeviceRole.desktop),
        throwsA(
          isA<FramingException>().having(
            (e) => e.code,
            'code',
            FramingErrorCode.messageTooLarge,
          ),
        ),
      );

      // Forged first fragment claiming > 16 MiB total_length must be rejected immediately.
      final forgedOver = Uint8List(10)
        ..[0] = fragmentMarker
        ..[9] = 0x7b;
      ByteData.sublistView(forgedOver, 0, 9)
        ..setUint32(
          1,
          ProtocolConstants.mobileMaxMessageBytes + 1,
          Endian.big,
        )
        ..setUint32(5, 0, Endian.big);
      expect(
        () => mobileRx.pushFrame(forgedOver),
        throwsA(
          isA<FramingException>().having(
            (e) => e.code,
            'code',
            FramingErrorCode.invalidTotalLength,
          ),
        ),
      );

      // Custom smaller limit reassembler rejects frames above its configured ceiling.
      final strictRx = FrameReassembler(maxMessageBytes: 128 * 1024);
      final medium = Uint8List.fromList(List<int>.filled(200 * 1024, 0x64));
      final mediumFrames = encodeFramesForRole(medium, DeviceRole.desktop);
      expect(
        () => strictRx.pushFrame(mediumFrames[0]),
        throwsA(
          isA<FramingException>().having(
            (e) => e.code,
            'code',
            FramingErrorCode.invalidTotalLength,
          ),
        ),
      );
      final desktopRx = FrameReassembler.forRole(DeviceRole.desktop);
      Uint8List? desktopOut;
      for (final frame in mediumFrames) {
        desktopOut = desktopRx.pushFrame(frame);
      }
      expect(desktopOut, equals(medium));
    });

    test(
      'rejects interleaving, bad offsets, total_length == 0, and malformed headers',
      () {
        final payload = Uint8List.fromList(
          List<int>.filled(
            ProtocolConstants.maxNoisePlaintextBytes + 100,
            0x7a,
          ),
        );
        final frames = encodeFramesForRole(payload, DeviceRole.mobile);
        final rx = FrameReassembler.forRole(DeviceRole.mobile);

        // Interleaved non-fragment frame while fragment reassembly is active.
        expect(rx.pushFrame(frames[0]), isNull);
        expect(
          () => rx.pushFrame(utf8.encode('{"jsonrpc":"2.0"}')),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.interleavedFrame,
            ),
          ),
        );
        expect(rx.isInProgress, isFalse);

        // Interleaved fragment with mismatched total_length.
        expect(rx.pushFrame(frames[0]), isNull);
        final mismatchedTotal = Uint8List.fromList(frames[1]);
        ByteData.sublistView(
          mismatchedTotal,
          0,
          9,
        ).setUint32(1, payload.length + 1, Endian.big);
        expect(
          () => rx.pushFrame(mismatchedTotal),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.interleavedFragment,
            ),
          ),
        );
        expect(rx.isInProgress, isFalse);

        // Non-zero starting offset.
        expect(
          () => rx.pushFrame(frames[1]),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.unexpectedOffset,
            ),
          ),
        );

        // Gap in offset that exceeds total_length -> fragmentOutOfBounds.
        expect(rx.pushFrame(frames[0]), isNull);
        final gappedOutOfBounds = Uint8List.fromList(frames[1]);
        ByteData.sublistView(
          gappedOutOfBounds,
          0,
          9,
        ).setUint32(5, ProtocolConstants.maxFragmentChunkBytes + 1, Endian.big);
        expect(
          () => rx.pushFrame(gappedOutOfBounds),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.fragmentOutOfBounds,
            ),
          ),
        );

        // Duplicate / backward offset inside bounds -> unexpectedOffset.
        expect(rx.pushFrame(frames[0]), isNull);
        final backwardOffset = Uint8List.fromList(frames[1]);
        ByteData.sublistView(
          backwardOffset,
          0,
          9,
        ).setUint32(5, ProtocolConstants.maxFragmentChunkBytes - 1, Endian.big);
        expect(
          () => rx.pushFrame(backwardOffset),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.unexpectedOffset,
            ),
          ),
        );

        // Zero-length chunk (9-byte header only).
        final headerOnly = Uint8List(9)..[0] = fragmentMarker;
        ByteData.sublistView(headerOnly)
          ..setUint32(1, 10, Endian.big)
          ..setUint32(5, 0, Endian.big);
        expect(
          () => rx.pushFrame(headerOnly),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.malformedFragmentHeader,
            ),
          ),
        );

        // total_length == 0 rejected.
        final zeroTotal = Uint8List(10)
          ..[0] = fragmentMarker
          ..[9] = 0x61;
        expect(
          () => rx.pushFrame(zeroTotal),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.invalidTotalLength,
            ),
          ),
        );

        // Single-frame starting with 0x00 rejected on encode.
        expect(
          () => encodeFrames(<int>[0x00, 0x7b, 0x7d]),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.invalidSingleFramePrefix,
            ),
          ),
        );

        // Empty message / empty frame / oversized frame rejected.
        expect(
          () => encodeFrames(const <int>[]),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.emptyMessage,
            ),
          ),
        );
        expect(
          () => rx.pushFrame(const <int>[]),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.emptyFrame,
            ),
          ),
        );
        expect(
          () => rx.pushFrame(
            Uint8List(ProtocolConstants.maxNoisePlaintextBytes + 1),
          ),
          throwsA(
            isA<FramingException>().having(
              (e) => e.code,
              'code',
              FramingErrorCode.frameTooLarge,
            ),
          ),
        );
      },
    );

    test(
      'forged large first fragment does not pre-allocate total_length (anti-OOM)',
      () {
        // Feed many forged 10-byte first fragments claiming 16 MiB total_length into
        // independent Desktop reassemblers; with lazy chunk allocation this uses ~KB, not GB.
        final forged = Uint8List(10)
          ..[0] = fragmentMarker
          ..[9] = 0x7b;
        ByteData.sublistView(forged, 0, 9)
          ..setUint32(1, ProtocolConstants.desktopMaxMessageBytes, Endian.big)
          ..setUint32(5, 0, Endian.big);

        final reassemblers = <FrameReassembler>[];
        for (var i = 0; i < 64; i++) {
          final rx = FrameReassembler.forRole(DeviceRole.desktop);
          expect(rx.pushFrame(forged), isNull);
          expect(rx.isInProgress, isTrue);
          reassemblers.add(rx);
        }
        for (final rx in reassemblers) {
          rx.reset();
          expect(rx.isInProgress, isFalse);
        }
      },
    );

    test('encodeJsonFramesForRole roundtrips large JSON cleanly', () {
      final largeJson = <String, Object?>{
        'jsonrpc': '2.0',
        'id': 'req-large',
        'method': 'thread.events',
        'params': <String, Object?>{'blob': 'x' * 90000},
      };
      final frames = encodeJsonFramesForRole(largeJson, DeviceRole.mobile);
      expect(frames.length, equals(2));

      final rx = FrameReassembler.forRole(DeviceRole.mobile);
      expect(rx.pushFrame(frames[0]), isNull);
      final assembled = rx.pushFrame(frames[1])!;
      expect(jsonDecode(utf8.decode(assembled)), equals(largeJson));
    });
  });
}
