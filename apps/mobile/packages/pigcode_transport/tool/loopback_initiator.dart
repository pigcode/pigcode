import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:pigcode_transport/pigcode_transport.dart';

const int _defaultFragmentedPayloadBytes = 70000;
const int _defaultTimeoutSecs = 10;

Future<void> main(List<String> args) async {
  try {
    final config = _LoopbackConfig.parse(args);
    if (config.showHelp) {
      stderr.writeln(_LoopbackConfig.usage);
      return;
    }

    final result = await _runLoopback(config);
    stdout.writeln(jsonEncode(result));
  } catch (err) {
    stderr.writeln(
      jsonEncode(<String, Object?>{'ok': false, 'error': err.toString()}),
    );
    exitCode = 1;
  }
}

Future<Map<String, Object?>> _runLoopback(_LoopbackConfig config) async {
  final uri = Uri.parse(config.url);
  final remotePublicKey = NoisePublicKey.fromBase64Url(config.remotePublicKey);
  final localKeyPair = config.localPrivateKey != null
      ? await NoiseStaticKeyPair.fromPrivateKeyBase64Url(
          config.localPrivateKey!,
        )
      : await NoiseStaticKeyPair.generate();

  final timeout = Duration(seconds: config.timeoutSecs);
  final channel = await LanWebSocketChannel.connect(
    uri,
    timeout: timeout,
    pingInterval: null,
  );

  final (session, msg1Payload) = await NoiseFramedSession.handshakeInitiator(
    channel: channel,
    localKeyPair: localKeyPair,
    remotePublicKey: remotePublicKey,
    msg0Payload: utf8.encode(config.msg0Payload),
    prologue: utf8.encode(config.prologue),
    role: DeviceRole.mobile,
    stepTimeout: timeout,
  );

  try {
    // 1. Single-frame echo verification (<= 65_519 B).
    final singlePayload = Uint8List.fromList(
      utf8.encode(
        jsonEncode(<String, Object?>{
          'kind': 'single',
          'seq': 1,
          'text': 'pigcode-rust-dart-loopback',
        }),
      ),
    );
    final singleFrames = encodeFramesForRole(singlePayload, DeviceRole.mobile);
    if (singleFrames.length != 1) {
      throw StateError('Expected single frame for small loopback payload.');
    }
    await session.sendBytes(singlePayload);
    final echoedSingle = await session.nextMessage(timeout: timeout);
    final singleEchoVerified = _bytesEqual(singlePayload, echoedSingle);
    if (!singleEchoVerified) {
      throw StateError(
        'Single-frame echo mismatch: sent ${singlePayload.length} B, '
        'received ${echoedSingle.length} B.',
      );
    }

    // 2. Multi-frame 9B fragmented echo verification (> 65_519 B).
    final fragmentedPayload = _buildExactLengthJson(config.payloadBytes);
    final fragmentedFrames = encodeFramesForRole(
      fragmentedPayload,
      DeviceRole.mobile,
    );
    if (fragmentedFrames.length < 2) {
      throw StateError(
        'Expected >= 2 fragments for payload length ${fragmentedPayload.length}.',
      );
    }
    await session.sendBytes(fragmentedPayload);
    final echoedFragmented = await session.nextMessage(timeout: timeout);
    final fragmentedEchoVerified = _bytesEqual(
      fragmentedPayload,
      echoedFragmented,
    );
    if (!fragmentedEchoVerified) {
      throw StateError(
        'Fragmented echo mismatch: sent ${fragmentedPayload.length} B, '
        'received ${echoedFragmented.length} B.',
      );
    }

    final confirmationCode = session.verificationCode;
    final handshakeHash = bytesToHex(session.handshakeHash);

    return <String, Object?>{
      'ok': true,
      'confirmationCode': confirmationCode,
      'verificationCode': confirmationCode,
      'handshakeHash': handshakeHash,
      'localPublicKey': localKeyPair.publicKeyBase64Url,
      'remotePublicKey': remotePublicKey.toBase64Url(),
      'msg1PayloadBytes': msg1Payload.length,
      'singleFrameBytes': singlePayload.length,
      'fragmentedPayloadBytes': fragmentedPayload.length,
      'fragmentCount': fragmentedFrames.length,
      'singleEchoVerified': singleEchoVerified,
      'fragmentedEchoVerified': fragmentedEchoVerified,
      'echoVerified': singleEchoVerified && fragmentedEchoVerified,
    };
  } finally {
    await session.close(WebSocketStatus.normalClosure, 'loopback complete');
  }
}

Uint8List _buildExactLengthJson(int targetBytes) {
  const prefix = '{"kind":"fragmented","seq":2,"data":"';
  const suffix = '"}';
  const overhead = prefix.length + suffix.length;
  if (targetBytes <= overhead) {
    throw ArgumentError.value(
      targetBytes,
      'payloadBytes',
      'Must exceed JSON overhead ($overhead bytes).',
    );
  }
  final fillLen = targetBytes - overhead;
  final out = Uint8List(targetBytes);
  final prefixBytes = utf8.encode(prefix);
  final suffixBytes = utf8.encode(suffix);
  out.setRange(0, prefixBytes.length, prefixBytes);
  // Deterministic non-repeating ASCII pattern for byte-exact echo verification.
  for (var i = 0; i < fillLen; i++) {
    out[prefixBytes.length + i] = 0x61 + (i % 26); // 'a'..'z'
  }
  out.setRange(targetBytes - suffixBytes.length, targetBytes, suffixBytes);
  return out;
}

bool _bytesEqual(List<int> a, List<int> b) {
  if (a.length != b.length) {
    return false;
  }
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) {
      return false;
    }
  }
  return true;
}

final class _LoopbackConfig {
  const _LoopbackConfig({
    required this.showHelp,
    required this.url,
    required this.remotePublicKey,
    this.localPrivateKey,
    required this.prologue,
    required this.msg0Payload,
    required this.payloadBytes,
    required this.timeoutSecs,
  });

  final bool showHelp;
  final String url;
  final String remotePublicKey;
  final String? localPrivateKey;
  final String prologue;
  final String msg0Payload;
  final int payloadBytes;
  final int timeoutSecs;

  static const String usage = '''
Usage: dart run tool/loopback_initiator.dart \\
  --url ws://127.0.0.1:<port>/ws \\
  --remote-public-key <43-char-b64url> \\
  [--local-private-key <43-char-b64url>] \\
  [--prologue pigcode-v1] \\
  [--msg0-payload ""] \\
  [--payload-bytes 70000] \\
  [--timeout-secs 10]
''';

  factory _LoopbackConfig.parse(List<String> args) {
    String? url;
    String? remotePublicKey;
    String? localPrivateKey;
    var prologue = ProtocolConstants.noiseDefaultPrologue;
    var msg0Payload = '';
    var payloadBytes = _defaultFragmentedPayloadBytes;
    var timeoutSecs = _defaultTimeoutSecs;

    var i = 0;
    while (i < args.length) {
      final arg = args[i];
      if (arg == '--help' || arg == '-h') {
        return const _LoopbackConfig(
          showHelp: true,
          url: '',
          remotePublicKey: '',
          prologue: ProtocolConstants.noiseDefaultPrologue,
          msg0Payload: '',
          payloadBytes: _defaultFragmentedPayloadBytes,
          timeoutSecs: _defaultTimeoutSecs,
        );
      }

      String key;
      String value;
      final eq = arg.indexOf('=');
      if (eq > 0 && arg.startsWith('--')) {
        key = arg.substring(0, eq);
        value = arg.substring(eq + 1);
      } else {
        key = arg;
        if (i + 1 >= args.length) {
          throw FormatException('Missing value for option "$key".');
        }
        value = args[++i];
      }

      switch (key) {
        case '--url':
          url = value;
        case '--remote-public-key':
          remotePublicKey = value;
        case '--local-private-key':
          localPrivateKey = value;
        case '--prologue':
          prologue = value;
        case '--msg0-payload':
          msg0Payload = value;
        case '--payload-bytes':
          final parsed = int.tryParse(value);
          if (parsed == null ||
              parsed <= ProtocolConstants.maxNoisePlaintextBytes ||
              parsed > ProtocolConstants.mobileMaxMessageBytes) {
            throw const FormatException(
              '--payload-bytes must be an integer in '
              '${ProtocolConstants.maxNoisePlaintextBytes + 1}..${ProtocolConstants.mobileMaxMessageBytes}.',
            );
          }
          payloadBytes = parsed;
        case '--timeout-secs':
          final parsed = int.tryParse(value);
          if (parsed == null || parsed <= 0) {
            throw const FormatException(
              '--timeout-secs must be a positive integer.',
            );
          }
          timeoutSecs = parsed;
        default:
          throw FormatException('Unknown option "$key".');
      }
      i += 1;
    }

    if (url == null || url.isEmpty) {
      throw const FormatException('Missing required option --url.');
    }
    if (remotePublicKey == null || remotePublicKey.isEmpty) {
      throw const FormatException(
        'Missing required option --remote-public-key.',
      );
    }

    return _LoopbackConfig(
      showHelp: false,
      url: url,
      remotePublicKey: remotePublicKey,
      localPrivateKey: localPrivateKey,
      prologue: prologue,
      msg0Payload: msg0Payload,
      payloadBytes: payloadBytes,
      timeoutSecs: timeoutSecs,
    );
  }
}
