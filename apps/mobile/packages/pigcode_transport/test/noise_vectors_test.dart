import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:test/test.dart';

File _resolveNoiseFixture() {
  const candidates = <String>[
    '../../../../crates/pigcode-protocol/fixtures/noise-ik-v1.json',
    '../../crates/pigcode-protocol/fixtures/noise-ik-v1.json',
    'crates/pigcode-protocol/fixtures/noise-ik-v1.json',
  ];
  for (final candidate in candidates) {
    final file = File(candidate);
    if (file.existsSync()) {
      return file;
    }
  }
  throw StateError(
    'Unable to locate noise-ik-v1.json from cwd "${Directory.current.path}".',
  );
}

void main() {
  group('Noise_IK_25519_ChaChaPoly_SHA256 golden vectors (noise-ik-v1.json)', () {
    late Map<String, Object?> fixture;
    late List<Map<String, Object?>> vectors;

    setUpAll(() {
      final raw = _resolveNoiseFixture().readAsStringSync();
      fixture = jsonDecode(raw) as Map<String, Object?>;
      vectors = (fixture['vectors']! as List<Object?>)
          .cast<Map<String, Object?>>();
    });

    test(
      'fixture metadata matches ProtocolConstants and includes all 3 vectors',
      () {
        expect(fixture['version'], equals(1));
        expect(fixture['suite'], equals(ProtocolConstants.noiseProtocolName));
        expect(
          fixture['pairingCheckDomain'],
          equals(ProtocolConstants.pairingCheckDomain),
        );
        expect(vectors.length, greaterThanOrEqualTo(3));
        final names = vectors.map((v) => v['name']! as String).toList();
        expect(
          names,
          containsAll(<String>[
            'cacophony-ik-25519-chachapoly-sha256',
            'noise-ik-empty-prologue',
            'pigcode-v1-ik',
          ]),
        );
      },
    );

    test(
      'all 3 golden vectors match Rust snow 0.10 byte-for-byte on both sides',
      () async {
        for (final vector in vectors) {
          final name = vector['name']! as String;
          expect(
            vector['protocol_name'],
            equals(ProtocolConstants.noiseProtocolName),
            reason: '$name protocol_name',
          );

          final initPrologue = hexToBytes(vector['init_prologue']! as String);
          final respPrologue = hexToBytes(vector['resp_prologue']! as String);
          final initStatic = await NoiseStaticKeyPair.fromPrivateKeyBytes(
            hexToBytes(vector['init_static']! as String),
          );
          final respStatic = await NoiseStaticKeyPair.fromPrivateKeyBytes(
            hexToBytes(vector['resp_static']! as String),
          );
          final initRemoteStatic = NoisePublicKey.fromBytes(
            hexToBytes(vector['init_remote_static']! as String),
          );
          final initEphemeral = hexToBytes(vector['init_ephemeral']! as String);
          final respEphemeral = hexToBytes(vector['resp_ephemeral']! as String);

          expect(
            respStatic.publicKey,
            equals(initRemoteStatic),
            reason:
                '$name responder derived public key must match init_remote_static',
          );

          final initiator = await NoiseHandshake.initiator(
            localKeyPair: initStatic,
            remotePublicKey: initRemoteStatic,
            prologue: initPrologue,
            ephemeralPrivateKey: initEphemeral,
          );
          final responder = await NoiseHandshake.responder(
            localKeyPair: respStatic,
            prologue: respPrologue,
            ephemeralPrivateKey: respEphemeral,
          );

          final messages = (vector['messages']! as List<Object?>)
              .cast<Map<String, Object?>>();
          expect(messages.length, greaterThanOrEqualTo(4), reason: name);

          // msg 0: initiator -> responder
          final p0 = hexToBytes(messages[0]['payload']! as String);
          final c0Expected = hexToBytes(messages[0]['ciphertext']! as String);
          final c0 = await initiator.writeMessage(p0);
          expect(c0, equals(c0Expected), reason: '$name msg_0 ciphertext');
          final p0Read = await responder.readMessage(c0);
          expect(p0Read, equals(p0), reason: '$name msg_0 payload');
          expect(
            responder.remoteStatic,
            equals(initStatic.publicKey),
            reason: '$name responder authenticated initiator static key',
          );

          // msg 1: responder -> initiator
          final p1 = hexToBytes(messages[1]['payload']! as String);
          final c1Expected = hexToBytes(messages[1]['ciphertext']! as String);
          final c1 = await responder.writeMessage(p1);
          expect(c1, equals(c1Expected), reason: '$name msg_1 ciphertext');
          final p1Read = await initiator.readMessage(c1);
          expect(p1Read, equals(p1), reason: '$name msg_1 payload');

          expect(initiator.isHandshakeFinished, isTrue, reason: name);
          expect(responder.isHandshakeFinished, isTrue, reason: name);

          final initTransport = await initiator.intoTransport();
          final respTransport = await responder.intoTransport();

          final expectedHash = hexToBytes(vector['handshake_hash']! as String);
          final expectedCode = vector['verification_code']! as String;

          expect(
            initTransport.handshakeHash,
            equals(expectedHash),
            reason: '$name initiator handshake_hash',
          );
          expect(
            respTransport.handshakeHash,
            equals(expectedHash),
            reason: '$name responder handshake_hash',
          );
          expect(
            initTransport.verificationCode,
            equals(expectedCode),
            reason: '$name initiator verification_code',
          );
          expect(
            respTransport.verificationCode,
            equals(expectedCode),
            reason: '$name responder verification_code',
          );
          expect(initTransport.remoteStatic, equals(respStatic.publicKey));
          expect(respTransport.remoteStatic, equals(initStatic.publicKey));

          // Transport messages alternate: msg 2 (init -> resp), msg 3 (resp -> init), ...
          for (var idx = 2; idx < messages.length; idx++) {
            final pt = hexToBytes(messages[idx]['payload']! as String);
            final ctExpected = hexToBytes(
              messages[idx]['ciphertext']! as String,
            );
            final Uint8List ct;
            final Uint8List dec;
            if (idx.isEven) {
              ct = await initTransport.encrypt(pt);
              dec = await respTransport.decrypt(ct);
            } else {
              ct = await respTransport.encrypt(pt);
              dec = await initTransport.decrypt(ct);
            }
            expect(ct, equals(ctExpected), reason: '$name msg_$idx ciphertext');
            expect(dec, equals(pt), reason: '$name msg_$idx plaintext');
          }
        }
      },
    );
  });

  group('Noise IK security boundaries & error handling', () {
    test(
      'keypair generation, base64url encoding, fingerprint, and zeroize roundtrip',
      () async {
        final kp = await NoiseStaticKeyPair.generate();
        final pubB64 = kp.publicKeyBase64Url;
        expect(pubB64.length, equals(ProtocolConstants.staticKeyB64UrlLen));
        expect(NoisePublicKey.fromBase64Url(pubB64), equals(kp.publicKey));

        final fp = await kp.fingerprintHex();
        expect(isValidHexId(fp), isTrue);

        final rebuilt = await NoiseStaticKeyPair.fromPrivateKeyBase64Url(
          kp.privateKeyBase64Url,
        );
        expect(rebuilt.publicKey, equals(kp.publicKey));

        kp.zeroize();
        expect(kp.privateKeyBytes.every((b) => b == 0), isTrue);
      },
    );

    test(
      'rejects weak all-zero keys, malformed base64url, and low-order Curve25519 points',
      () async {
        expect(
          () => NoisePublicKey.fromBytes(Uint8List(32)),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.weakKey,
            ),
          ),
        );

        expect(
          () => NoisePublicKey.fromBase64Url('too-short'),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.invalidKeyEncoding,
            ),
          ),
        );

        final padded =
            '${encodeBase64Url32(Uint8List.fromList(List<int>.filled(32, 7)))}=';
        expect(
          () => NoisePublicKey.fromBase64Url(padded),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.invalidKeyEncoding,
            ),
          ),
        );

        // Low-order Curve25519 point (u = 1) produces an all-zero X25519 shared secret.
        final lowOrder = Uint8List(32)..[0] = 1;
        final weakRemote = NoisePublicKey.fromBytes(lowOrder);
        final peer = await NoiseStaticKeyPair.generate();
        final handshake = await NoiseHandshake.initiator(
          localKeyPair: peer,
          remotePublicKey: weakRemote,
        );
        await expectLater(
          handshake.writeMessage(utf8.encode('test')),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.weakKey,
            ),
          ),
        );
      },
    );

    test(
      'enforces 65519 B plaintext / 65535 B ciphertext ceiling, tamper auth, and nonce retention',
      () async {
        final host = await NoiseStaticKeyPair.generate();
        final peer = await NoiseStaticKeyPair.generate();
        final init = await NoiseHandshake.initiator(
          localKeyPair: peer,
          remotePublicKey: host.publicKey,
        );
        final resp = await NoiseHandshake.responder(localKeyPair: host);

        // Oversized handshake msg 0 payload (> 65535 - 96) must fail cleanly.
        await expectLater(
          init.writeMessage(Uint8List(65500)),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.plaintextTooLarge,
            ),
          ),
        );

        // Cannot enter transport mode before handshake finishes.
        await expectLater(
          resp.intoTransport(),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.handshakeNotFinished,
            ),
          ),
        );

        final msg0 = await init.writeMessage(
          utf8.encode('{"type":"device.connect"}'),
        );
        expect(
          await resp.readMessage(msg0),
          equals(utf8.encode('{"type":"device.connect"}')),
        );
        final msg1 = await resp.writeMessage();
        expect(await init.readMessage(msg1), isEmpty);

        final initT = await init.intoTransport();
        final respT = await resp.intoTransport();

        expect(initT.verificationCode, equals(respT.verificationCode));
        expect(RegExp(r'^\d{6}$').hasMatch(initT.verificationCode), isTrue);

        // Exact max plaintext boundary (65_519 B -> 65_535 B ciphertext).
        final maxPt = Uint8List.fromList(
          List<int>.filled(ProtocolConstants.maxNoisePlaintextBytes, 0x61),
        );
        final maxCt = await initT.encrypt(maxPt);
        expect(maxCt.length, equals(ProtocolConstants.maxNoiseCiphertextBytes));
        expect(await respT.decrypt(maxCt), equals(maxPt));

        // Over-limit plaintext (65_520 B) rejected before encryption.
        await expectLater(
          initT.encrypt(
            Uint8List(ProtocolConstants.maxNoisePlaintextBytes + 1),
          ),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.plaintextTooLarge,
            ),
          ),
        );

        // Undersized and oversized ciphertext rejected cleanly.
        await expectLater(
          initT.decrypt(Uint8List(15)),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.invalidCiphertextLength,
            ),
          ),
        );
        await expectLater(
          initT.decrypt(
            Uint8List(ProtocolConstants.maxNoiseCiphertextBytes + 1),
          ),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.invalidCiphertextLength,
            ),
          ),
        );

        // Tampered ciphertext must fail auth WITHOUT incrementing receiveNonce.
        final validCt = await respT.encrypt(utf8.encode('hello pigcode'));
        final tampered = Uint8List.fromList(validCt)
          ..[validCt.length - 1] ^= 0x01;
        final nonceBefore = initT.receiveNonce;
        await expectLater(
          initT.decrypt(tampered),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.authenticationFailed,
            ),
          ),
        );
        expect(initT.receiveNonce, equals(nonceBefore));
        // Subsequent legitimate ciphertext with the original nonce still decrypts!
        expect(
          await initT.decrypt(validCt),
          equals(utf8.encode('hello pigcode')),
        );
        expect(initT.receiveNonce, equals(nonceBefore + 1));
      },
    );

    test(
      'enforces 0x7fffffffffffffff transport nonce overflow protection',
      () async {
        final host = await NoiseStaticKeyPair.generate();
        final peer = await NoiseStaticKeyPair.generate();
        final init = await NoiseHandshake.initiator(
          localKeyPair: peer,
          remotePublicKey: host.publicKey,
        );
        final resp = await NoiseHandshake.responder(localKeyPair: host);
        await resp.readMessage(await init.writeMessage());
        await init.readMessage(await resp.writeMessage());

        final initT = await init.intoTransport();
        final respT = await resp.intoTransport();

        // One below the limit succeeds and advances nonce to maxNoiseNonce.
        initT.debugSetNoncesForTesting(sendNonce: maxNoiseNonce - 1);
        respT.debugSetNoncesForTesting(receiveNonce: maxNoiseNonce - 1);
        final lastValid = await initT.encrypt(utf8.encode('last-frame'));
        expect(
          await respT.decrypt(lastValid),
          equals(utf8.encode('last-frame')),
        );
        expect(initT.sendNonce, equals(maxNoiseNonce));
        expect(respT.receiveNonce, equals(maxNoiseNonce));

        // At 0x7fffffffffffffff, both encrypt and decrypt must refuse immediately.
        await expectLater(
          initT.encrypt(utf8.encode('overflow')),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.nonceExhausted,
            ),
          ),
        );
        await expectLater(
          respT.decrypt(lastValid),
          throwsA(
            isA<NoiseException>().having(
              (e) => e.code,
              'code',
              NoiseErrorCode.nonceExhausted,
            ),
          ),
        );
      },
    );

    test('mismatched prologue fails handshake authentication', () async {
      final host = await NoiseStaticKeyPair.generate();
      final peer = await NoiseStaticKeyPair.generate();
      final init = await NoiseHandshake.initiator(
        localKeyPair: peer,
        remotePublicKey: host.publicKey,
        prologue: utf8.encode('pigcode-v1'),
      );
      final resp = await NoiseHandshake.responder(
        localKeyPair: host,
        prologue: utf8.encode('wrong-prologue'),
      );
      final msg0 = await init.writeMessage(utf8.encode('hi'));
      await expectLater(
        resp.readMessage(msg0),
        throwsA(
          isA<NoiseException>().having(
            (e) => e.code,
            'code',
            NoiseErrorCode.authenticationFailed,
          ),
        ),
      );
    });
  });
}
