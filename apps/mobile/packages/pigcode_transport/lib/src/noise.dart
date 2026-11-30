import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

/// Maximum safe non-negative signed 64-bit integer nonce on native Dart VMs.
///
/// Transport encryption/decryption refuses once the nonce counter reaches this
/// value so that incrementing never overflows into negative values.
const int maxNoiseNonce = 0x7fffffffffffffff;

/// Byte length of an AEAD Poly1305 authentication tag.
const int noiseAeadTagBytes = ProtocolConstants.noiseAeadTagBytes;

/// Noise_IK handshake msg 0 fixed overhead: 32B `e` + 48B encrypted `s` + 16B payload tag.
const int _ikMsg0OverheadBytes = 96;

/// Noise_IK handshake msg 1 fixed overhead: 32B `e` + 16B payload tag.
const int _ikMsg1OverheadBytes = 48;

final RegExp _strictB64Url32Pattern = RegExp(r'^[A-Za-z0-9_-]{43}$');
final RegExp _lowercaseHex64Pattern = RegExp(r'^[0-9a-f]{64}$');

final X25519 _x25519 = X25519();
final Chacha20 _chachaPoly = Chacha20.poly1305Aead();
final Sha256 _sha256 = Sha256();
final Hmac _hmacSha256 = Hmac.sha256();
final Random _secureRandom = Random.secure();

/// Error categories raised by [NoiseHandshake], [NoiseTransport], and key utilities.
enum NoiseErrorCode {
  invalidKeyEncoding,
  weakKey,
  plaintextTooLarge,
  invalidCiphertextLength,
  handshakeNotFinished,
  handshakeAlreadyFinished,
  unexpectedTurn,
  missingRemoteStatic,
  authenticationFailed,
  nonceExhausted,
  cryptoError,
}

/// Exception thrown on Noise key validation, handshake, or transport errors.
final class NoiseException implements Exception {
  const NoiseException(this.code, this.message, [this.cause]);

  final NoiseErrorCode code;
  final String message;
  final Object? cause;

  @override
  String toString() => 'NoiseException(${code.name}: $message)';
}

/// 32-byte X25519 static public key.
final class NoisePublicKey {
  NoisePublicKey._(this._bytes);

  /// Wraps raw 32-byte public key bytes, rejecting weak all-zero keys.
  factory NoisePublicKey.fromBytes(List<int> bytes) {
    if (bytes.length != ProtocolConstants.staticKeyBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidKeyEncoding,
        'Expected ${ProtocolConstants.staticKeyBytes}-byte public key, got ${bytes.length}.',
      );
    }
    final copy = Uint8List.fromList(bytes);
    if (_isAllZeroConstantTime(copy)) {
      throw const NoiseException(
        NoiseErrorCode.weakKey,
        'All-zero X25519 public key rejected.',
      );
    }
    return NoisePublicKey._(copy);
  }

  /// Decodes a canonical 43-character unpadded base64url public key.
  factory NoisePublicKey.fromBase64Url(String encoded) {
    final decoded = decodeBase64Url32(encoded);
    return NoisePublicKey.fromBytes(decoded);
  }

  final Uint8List _bytes;

  /// Returns a defensive copy of the raw 32-byte public key.
  Uint8List get bytes => Uint8List.fromList(_bytes);

  /// Encodes the public key as canonical 43-character unpadded base64url.
  String toBase64Url() => encodeBase64Url32(_bytes);

  /// Computes the canonical 64-char lowercase hex fingerprint `sha256_hex(raw_32B_pubkey)`.
  Future<String> fingerprintHex() => sha256Hex(_bytes);

  SimplePublicKey _toCryptoPublicKey() =>
      SimplePublicKey(_bytes, type: KeyPairType.x25519);

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is NoisePublicKey &&
          _constantTimeBytesEqual(_bytes, other._bytes));

  @override
  int get hashCode => Object.hashAll(_bytes);

  @override
  String toString() => 'NoisePublicKey(${toBase64Url()})';
}

/// X25519 static keypair (32-byte private seed + derived 32-byte public key).
final class NoiseStaticKeyPair {
  NoiseStaticKeyPair._(this._privateBytes, this.publicKey);

  final Uint8List _privateBytes;

  /// Derived 32-byte X25519 static public key.
  final NoisePublicKey publicKey;

  /// Generates a fresh X25519 static keypair using a CSPRNG.
  static Future<NoiseStaticKeyPair> generate() async {
    final seed = Uint8List(ProtocolConstants.staticKeyBytes);
    for (var i = 0; i < seed.length; i++) {
      seed[i] = _secureRandom.nextInt(256);
    }
    return fromPrivateKeyBytes(seed);
  }

  /// Reconstructs a static keypair from raw 32-byte private key material.
  static Future<NoiseStaticKeyPair> fromPrivateKeyBytes(List<int> bytes) async {
    if (bytes.length != ProtocolConstants.staticKeyBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidKeyEncoding,
        'Expected ${ProtocolConstants.staticKeyBytes}-byte private key, got ${bytes.length}.',
      );
    }
    final seed = Uint8List.fromList(bytes);
    final keyPair = await _x25519.newKeyPairFromSeed(seed);
    final pub = await keyPair.extractPublicKey();
    return NoiseStaticKeyPair._(seed, NoisePublicKey.fromBytes(pub.bytes));
  }

  /// Reconstructs a static keypair from a 43-character unpadded base64url private key.
  static Future<NoiseStaticKeyPair> fromPrivateKeyBase64Url(
    String encoded,
  ) async {
    return fromPrivateKeyBytes(decodeBase64Url32(encoded));
  }

  /// Returns a defensive copy of the raw 32-byte private key bytes.
  Uint8List get privateKeyBytes => Uint8List.fromList(_privateBytes);

  /// Encodes the 32-byte private key as 43-character unpadded base64url.
  String get privateKeyBase64Url => encodeBase64Url32(_privateBytes);

  /// Encodes the 32-byte public key as 43-character unpadded base64url.
  String get publicKeyBase64Url => publicKey.toBase64Url();

  /// Computes the canonical 64-char lowercase hex fingerprint of [publicKey].
  Future<String> fingerprintHex() => publicKey.fingerprintHex();

  /// Overwrites the in-memory private key buffer with zeros.
  void zeroize() {
    _privateBytes.fillRange(0, _privateBytes.length, 0);
  }

  @override
  String toString() =>
      'NoiseStaticKeyPair(publicKey: ${publicKey.toBase64Url()})';
}

/// Encodes 32 raw bytes as canonical 43-character unpadded base64url.
String encodeBase64Url32(List<int> bytes) {
  if (bytes.length != ProtocolConstants.staticKeyBytes) {
    throw NoiseException(
      NoiseErrorCode.invalidKeyEncoding,
      'Expected ${ProtocolConstants.staticKeyBytes} bytes for base64url encoding, got ${bytes.length}.',
    );
  }
  final encoded = base64Url.encode(bytes);
  return encoded.endsWith('=')
      ? encoded.substring(0, encoded.length - 1)
      : encoded;
}

/// Strictly decodes a 43-character unpadded base64url string into 32 raw bytes.
Uint8List decodeBase64Url32(String encoded) {
  if (encoded.length != ProtocolConstants.staticKeyB64UrlLen ||
      !_strictB64Url32Pattern.hasMatch(encoded)) {
    throw const NoiseException(
      NoiseErrorCode.invalidKeyEncoding,
      'Expected canonical 43-char unpadded base64url encoding of 32 bytes.',
    );
  }
  try {
    final decoded = base64Url.decode('$encoded=');
    if (decoded.length != ProtocolConstants.staticKeyBytes) {
      throw const NoiseException(
        NoiseErrorCode.invalidKeyEncoding,
        'Base64url key did not decode to 32 bytes.',
      );
    }
    // Reject non-canonical trailing padding bits just like Rust URL_SAFE_NO_PAD.
    if (encodeBase64Url32(decoded) != encoded) {
      throw const NoiseException(
        NoiseErrorCode.invalidKeyEncoding,
        'Non-canonical trailing bits in base64url key encoding.',
      );
    }
    return Uint8List.fromList(decoded);
  } on FormatException catch (err) {
    throw NoiseException(
      NoiseErrorCode.invalidKeyEncoding,
      'Malformed base64url key encoding.',
      err,
    );
  }
}

/// Derives the 6-digit zero-padded pairing verification code from a 32-byte Noise `handshake_hash`:
/// `u32_be(SHA-256("pigcode-pairing-check-v1" || handshake_hash)[0..4]) % 1_000_000`.
Future<String> deriveVerificationCode(List<int> handshakeHash) async {
  if (handshakeHash.length != 32) {
    throw NoiseException(
      NoiseErrorCode.cryptoError,
      'Expected 32-byte handshake hash, got ${handshakeHash.length}.',
    );
  }
  final domain = utf8.encode(ProtocolConstants.pairingCheckDomain);
  final input = Uint8List(domain.length + handshakeHash.length)
    ..setRange(0, domain.length, domain)
    ..setRange(
      domain.length,
      domain.length + handshakeHash.length,
      handshakeHash,
    );
  final digest = await _sha256.hash(input);
  final view = ByteData.sublistView(Uint8List.fromList(digest.bytes));
  final value = view.getUint32(0, Endian.big) % 1000000;
  return value.toString().padLeft(6, '0');
}

/// Computes lowercase hexadecimal SHA-256 of [bytes].
Future<String> sha256Hex(List<int> bytes) async {
  final digest = await _sha256.hash(bytes);
  return bytesToHex(digest.bytes);
}

/// Returns `true` if [value] is a canonical 64-character lowercase hexadecimal ID.
bool isValidHexId(String value) => _lowercaseHex64Pattern.hasMatch(value);

/// Compares two byte secrets in constant time by hashing both with SHA-256 first.
Future<bool> constantTimeEqSha256(List<int> a, List<int> b) async {
  final ha = (await _sha256.hash(a)).bytes;
  final hb = (await _sha256.hash(b)).bytes;
  return _constantTimeBytesEqual(ha, hb);
}

/// Formats bytes as lowercase hexadecimal.
String bytesToHex(List<int> bytes) {
  final buffer = StringBuffer();
  for (final byte in bytes) {
    buffer.write((byte & 0xff).toRadixString(16).padLeft(2, '0'));
  }
  return buffer.toString();
}

/// Parses an even-length hexadecimal string into raw bytes.
Uint8List hexToBytes(String hex) {
  if (hex.length.isOdd) {
    throw const FormatException('Hex string must have an even length.');
  }
  final out = Uint8List(hex.length ~/ 2);
  for (var i = 0; i < out.length; i++) {
    out[i] = int.parse(hex.substring(i * 2, i * 2 + 2), radix: 16);
  }
  return out;
}

/// Pure Dart `Noise_IK_25519_ChaChaPoly_SHA256` handshake state machine supporting
/// both initiator and responder roles, optional prologue, and deterministic ephemeral
/// injection for vector tests.
final class NoiseHandshake {
  NoiseHandshake._({
    required this.isInitiator,
    required this._localKeyPair,
    required this._symmetric,
    this._remoteStatic,
    this._injectedEphemeral,
  });

  /// Creates an IK initiator handshake.
  ///
  /// Defaults [prologue] to `utf8.encode('pigcode-v1')`. Pass [ephemeralPrivateKey]
  /// (32 bytes) only for deterministic golden-vector testing.
  static Future<NoiseHandshake> initiator({
    required NoiseStaticKeyPair localKeyPair,
    required NoisePublicKey remotePublicKey,
    List<int>? prologue,
    List<int>? ephemeralPrivateKey,
  }) async {
    final ephemeral = _validateOptionalEphemeral(ephemeralPrivateKey);
    final symmetric = await _SymmetricState.initialize(
      protocolName: ProtocolConstants.noiseProtocolName,
      prologue: prologue ?? utf8.encode(ProtocolConstants.noiseDefaultPrologue),
    );
    // IK pre-message: <- s
    await symmetric.mixHash(remotePublicKey._bytes);
    return NoiseHandshake._(
      isInitiator: true,
      localKeyPair: localKeyPair,
      symmetric: symmetric,
      remoteStatic: remotePublicKey,
      injectedEphemeral: ephemeral,
    );
  }

  /// Creates an IK responder handshake.
  ///
  /// Defaults [prologue] to `utf8.encode('pigcode-v1')`. Pass [ephemeralPrivateKey]
  /// (32 bytes) only for deterministic golden-vector testing.
  static Future<NoiseHandshake> responder({
    required NoiseStaticKeyPair localKeyPair,
    List<int>? prologue,
    List<int>? ephemeralPrivateKey,
  }) async {
    final ephemeral = _validateOptionalEphemeral(ephemeralPrivateKey);
    final symmetric = await _SymmetricState.initialize(
      protocolName: ProtocolConstants.noiseProtocolName,
      prologue: prologue ?? utf8.encode(ProtocolConstants.noiseDefaultPrologue),
    );
    // IK pre-message: <- s
    await symmetric.mixHash(localKeyPair.publicKey._bytes);
    return NoiseHandshake._(
      isInitiator: false,
      localKeyPair: localKeyPair,
      symmetric: symmetric,
      injectedEphemeral: ephemeral,
    );
  }

  /// Whether this endpoint is the IK initiator (`true`) or responder (`false`).
  final bool isInitiator;

  final NoiseStaticKeyPair _localKeyPair;
  final _SymmetricState _symmetric;
  final Uint8List? _injectedEphemeral;

  NoiseStaticKeyPair? _localEphemeral;
  NoisePublicKey? _remoteStatic;
  NoisePublicKey? _remoteEphemeral;
  int _messageIndex = 0;
  bool _consumed = false;

  /// Returns `true` once both IK handshake messages (msg 0 and msg 1) have completed.
  bool get isHandshakeFinished => _messageIndex == 2;

  /// Returns the authenticated remote static public key once known.
  NoisePublicKey? get remoteStatic => _remoteStatic;

  /// Returns a copy of the current 32-byte Noise handshake hash `h`.
  Uint8List get handshakeHash => Uint8List.fromList(_symmetric._h);

  /// Writes the next Noise IK handshake message carrying optional [payload].
  Future<Uint8List> writeMessage([List<int> payload = const <int>[]]) async {
    if (_consumed) {
      throw const NoiseException(
        NoiseErrorCode.handshakeAlreadyFinished,
        'Handshake has already transitioned to transport mode.',
      );
    }
    if (isInitiator && _messageIndex == 0) {
      return _writeInitiatorMsg0(payload);
    }
    if (!isInitiator && _messageIndex == 1) {
      return _writeResponderMsg1(payload);
    }
    throw NoiseException(
      NoiseErrorCode.unexpectedTurn,
      'Cannot write handshake message at index $_messageIndex for '
      '${isInitiator ? 'initiator' : 'responder'}.',
    );
  }

  /// Reads and authenticates an incoming Noise IK handshake message, returning its payload.
  Future<Uint8List> readMessage(List<int> message) async {
    if (_consumed) {
      throw const NoiseException(
        NoiseErrorCode.handshakeAlreadyFinished,
        'Handshake has already transitioned to transport mode.',
      );
    }
    if (message.isEmpty ||
        message.length > ProtocolConstants.maxNoiseCiphertextBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidCiphertextLength,
        'Noise handshake ciphertext length ${message.length} outside 1..=${ProtocolConstants.maxNoiseCiphertextBytes}.',
      );
    }
    if (!isInitiator && _messageIndex == 0) {
      return _readResponderMsg0(message);
    }
    if (isInitiator && _messageIndex == 1) {
      return _readInitiatorMsg1(message);
    }
    throw NoiseException(
      NoiseErrorCode.unexpectedTurn,
      'Cannot read handshake message at index $_messageIndex for '
      '${isInitiator ? 'initiator' : 'responder'}.',
    );
  }

  /// Extracts `handshakeHash`, `remoteStatic`, and the 6-digit verification code and
  /// transitions into authenticated [NoiseTransport] mode.
  Future<NoiseTransport> intoTransport() async {
    if (_consumed) {
      throw const NoiseException(
        NoiseErrorCode.handshakeAlreadyFinished,
        'Handshake has already transitioned to transport mode.',
      );
    }
    if (!isHandshakeFinished) {
      throw const NoiseException(
        NoiseErrorCode.handshakeNotFinished,
        'Noise IK handshake is not finished yet.',
      );
    }
    final remoteStatic = _remoteStatic;
    if (remoteStatic == null) {
      throw const NoiseException(
        NoiseErrorCode.missingRemoteStatic,
        'Missing remote static public key after handshake.',
      );
    }
    final hash = Uint8List.fromList(_symmetric._h);
    final verificationCode = await deriveVerificationCode(hash);
    final split = await _symmetric.split();
    _consumed = true;
    _localEphemeral?.zeroize();

    final sendCipher = isInitiator ? split.$1 : split.$2;
    final receiveCipher = isInitiator ? split.$2 : split.$1;
    return NoiseTransport._(
      sendCipher: sendCipher,
      receiveCipher: receiveCipher,
      handshakeHash: hash,
      remoteStatic: remoteStatic,
      verificationCode: verificationCode,
    );
  }

  Future<Uint8List> _writeInitiatorMsg0(List<int> payload) async {
    const maxPayload =
        ProtocolConstants.maxNoiseCiphertextBytes - _ikMsg0OverheadBytes;
    if (payload.length > maxPayload) {
      throw NoiseException(
        NoiseErrorCode.plaintextTooLarge,
        'Noise IK msg 0 payload (${payload.length} B) exceeds limit of $maxPayload B.',
      );
    }
    final rs = _remoteStatic!;
    final e = _injectedEphemeral != null
        ? await NoiseStaticKeyPair.fromPrivateKeyBytes(_injectedEphemeral)
        : await NoiseStaticKeyPair.generate();
    _localEphemeral = e;

    // -> e
    final ePub = e.publicKey._bytes;
    await _symmetric.mixHash(ePub);
    // -> es
    await _symmetric.mixKey(await _dh(e, rs));
    // -> s
    final encryptedStatic = await _symmetric.encryptAndHash(
      _localKeyPair.publicKey._bytes,
    );
    // -> ss
    await _symmetric.mixKey(await _dh(_localKeyPair, rs));
    // -> payload
    final encryptedPayload = await _symmetric.encryptAndHash(payload);

    final out = Uint8List(
      ePub.length + encryptedStatic.length + encryptedPayload.length,
    );
    var offset = 0;
    out.setRange(offset, offset + ePub.length, ePub);
    offset += ePub.length;
    out.setRange(offset, offset + encryptedStatic.length, encryptedStatic);
    offset += encryptedStatic.length;
    out.setRange(offset, offset + encryptedPayload.length, encryptedPayload);
    _messageIndex = 1;
    return out;
  }

  Future<Uint8List> _readResponderMsg0(List<int> message) async {
    if (message.length < _ikMsg0OverheadBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidCiphertextLength,
        'Noise IK msg 0 too short: expected >= $_ikMsg0OverheadBytes B, got ${message.length} B.',
      );
    }
    final data = Uint8List.fromList(message);
    final reBytes = Uint8List.sublistView(data, 0, 32);
    final encryptedStatic = Uint8List.sublistView(data, 32, 80);
    final encryptedPayload = Uint8List.sublistView(data, 80);

    // -> e
    final re = NoisePublicKey.fromBytes(reBytes);
    _remoteEphemeral = re;
    await _symmetric.mixHash(re._bytes);
    // -> es
    await _symmetric.mixKey(await _dh(_localKeyPair, re));
    // -> s
    final rsBytes = await _symmetric.decryptAndHash(encryptedStatic);
    final rs = NoisePublicKey.fromBytes(rsBytes);
    _remoteStatic = rs;
    // -> ss
    await _symmetric.mixKey(await _dh(_localKeyPair, rs));
    // -> payload
    final payload = await _symmetric.decryptAndHash(encryptedPayload);
    _messageIndex = 1;
    return payload;
  }

  Future<Uint8List> _writeResponderMsg1(List<int> payload) async {
    const maxPayload =
        ProtocolConstants.maxNoiseCiphertextBytes - _ikMsg1OverheadBytes;
    if (payload.length > maxPayload) {
      throw NoiseException(
        NoiseErrorCode.plaintextTooLarge,
        'Noise IK msg 1 payload (${payload.length} B) exceeds limit of $maxPayload B.',
      );
    }
    final re = _remoteEphemeral!;
    final rs = _remoteStatic!;
    final e = _injectedEphemeral != null
        ? await NoiseStaticKeyPair.fromPrivateKeyBytes(_injectedEphemeral)
        : await NoiseStaticKeyPair.generate();
    _localEphemeral = e;

    // <- e
    final ePub = e.publicKey._bytes;
    await _symmetric.mixHash(ePub);
    // <- ee
    await _symmetric.mixKey(await _dh(e, re));
    // <- se
    await _symmetric.mixKey(await _dh(e, rs));
    // <- payload
    final encryptedPayload = await _symmetric.encryptAndHash(payload);

    final out = Uint8List(ePub.length + encryptedPayload.length)
      ..setRange(0, ePub.length, ePub)
      ..setRange(
        ePub.length,
        ePub.length + encryptedPayload.length,
        encryptedPayload,
      );
    _messageIndex = 2;
    return out;
  }

  Future<Uint8List> _readInitiatorMsg1(List<int> message) async {
    if (message.length < _ikMsg1OverheadBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidCiphertextLength,
        'Noise IK msg 1 too short: expected >= $_ikMsg1OverheadBytes B, got ${message.length} B.',
      );
    }
    final data = Uint8List.fromList(message);
    final reBytes = Uint8List.sublistView(data, 0, 32);
    final encryptedPayload = Uint8List.sublistView(data, 32);

    final e = _localEphemeral!;
    // <- e
    final re = NoisePublicKey.fromBytes(reBytes);
    _remoteEphemeral = re;
    await _symmetric.mixHash(re._bytes);
    // <- ee
    await _symmetric.mixKey(await _dh(e, re));
    // <- se
    await _symmetric.mixKey(await _dh(_localKeyPair, re));
    // <- payload
    final payload = await _symmetric.decryptAndHash(encryptedPayload);
    _messageIndex = 2;
    return payload;
  }

  static Uint8List? _validateOptionalEphemeral(List<int>? bytes) {
    if (bytes == null) {
      return null;
    }
    if (bytes.length != ProtocolConstants.staticKeyBytes) {
      throw const NoiseException(
        NoiseErrorCode.invalidKeyEncoding,
        'Injected ephemeral private key must be ${ProtocolConstants.staticKeyBytes} bytes.',
      );
    }
    return Uint8List.fromList(bytes);
  }
}

/// Authenticated Noise_IK transport session carrying post-handshake metadata.
final class NoiseTransport {
  NoiseTransport._({
    required this._sendCipher,
    required this._receiveCipher,
    required this._handshakeHash,
    required this.remoteStatic,
    required this.verificationCode,
  });

  final _CipherState _sendCipher;
  final _CipherState _receiveCipher;
  final Uint8List _handshakeHash;

  /// Authenticated static public key of the remote peer.
  final NoisePublicKey remoteStatic;

  /// 6-digit zero-padded verification code derived from [handshakeHash].
  final String verificationCode;

  /// Defensive copy of the 32-byte Noise handshake hash `h`.
  Uint8List get handshakeHash => Uint8List.fromList(_handshakeHash);

  /// Current outbound transport nonce counter.
  int get sendNonce => _sendCipher._nonce;

  /// Current inbound transport nonce counter.
  int get receiveNonce => _receiveCipher._nonce;

  /// Sets internal nonce counters for boundary/overflow unit tests.
  void debugSetNoncesForTesting({int? sendNonce, int? receiveNonce}) {
    if (sendNonce != null) {
      if (sendNonce < 0) {
        throw ArgumentError.value(
          sendNonce,
          'sendNonce',
          'Must be non-negative',
        );
      }
      _sendCipher._nonce = sendNonce;
    }
    if (receiveNonce != null) {
      if (receiveNonce < 0) {
        throw ArgumentError.value(
          receiveNonce,
          'receiveNonce',
          'Must be non-negative',
        );
      }
      _receiveCipher._nonce = receiveNonce;
    }
  }

  /// Encrypts one plaintext frame (`<= 65_519 B`) into ciphertext (`<= 65_535 B`).
  Future<Uint8List> encrypt(List<int> plaintext) async {
    if (plaintext.length > ProtocolConstants.maxNoisePlaintextBytes) {
      throw NoiseException(
        NoiseErrorCode.plaintextTooLarge,
        'Noise plaintext length ${plaintext.length} exceeds limit of ${ProtocolConstants.maxNoisePlaintextBytes} bytes.',
      );
    }
    return _sendCipher.encryptWithAd(const <int>[], plaintext);
  }

  /// Decrypts and authenticates one ciphertext frame (`16..=65_535 B`).
  Future<Uint8List> decrypt(List<int> ciphertext) async {
    if (ciphertext.length < noiseAeadTagBytes ||
        ciphertext.length > ProtocolConstants.maxNoiseCiphertextBytes) {
      throw NoiseException(
        NoiseErrorCode.invalidCiphertextLength,
        'Noise ciphertext length ${ciphertext.length} outside $noiseAeadTagBytes..=${ProtocolConstants.maxNoiseCiphertextBytes}.',
      );
    }
    return _receiveCipher.decryptWithAd(const <int>[], ciphertext);
  }
}

final class _CipherState {
  SecretKey? _key;
  int _nonce = 0;

  bool get hasKey => _key != null;

  void initializeKey(Uint8List keyBytes) {
    _key = SecretKey(Uint8List.fromList(keyBytes));
    _nonce = 0;
  }

  Future<Uint8List> encryptWithAd(List<int> ad, List<int> plaintext) async {
    final key = _key;
    if (key == null) {
      return Uint8List.fromList(plaintext);
    }
    final nonce = _nextNonceBytes();
    final secretBox = await _chachaPoly.encrypt(
      plaintext,
      secretKey: key,
      nonce: nonce,
      aad: ad,
    );
    _nonce += 1;
    final ct = secretBox.cipherText;
    final mac = secretBox.mac.bytes;
    final out = Uint8List(ct.length + mac.length)
      ..setRange(0, ct.length, ct)
      ..setRange(ct.length, ct.length + mac.length, mac);
    return out;
  }

  Future<Uint8List> decryptWithAd(List<int> ad, List<int> ciphertext) async {
    final key = _key;
    if (key == null) {
      return Uint8List.fromList(ciphertext);
    }
    if (ciphertext.length < noiseAeadTagBytes) {
      throw const NoiseException(
        NoiseErrorCode.invalidCiphertextLength,
        'AEAD ciphertext shorter than $noiseAeadTagBytes-byte tag.',
      );
    }
    final nonce = _nextNonceBytes();
    final ctLen = ciphertext.length - noiseAeadTagBytes;
    final data = Uint8List.fromList(ciphertext);
    final secretBox = SecretBox(
      Uint8List.sublistView(data, 0, ctLen),
      nonce: nonce,
      mac: Mac(Uint8List.sublistView(data, ctLen)),
    );
    try {
      final plaintext = await _chachaPoly.decrypt(
        secretBox,
        secretKey: key,
        aad: ad,
      );
      _nonce += 1;
      return Uint8List.fromList(plaintext);
    } on SecretBoxAuthenticationError catch (err) {
      throw NoiseException(
        NoiseErrorCode.authenticationFailed,
        'Noise ChaCha20-Poly1305 authentication failed.',
        err,
      );
    }
  }

  Uint8List _nextNonceBytes() {
    if (_nonce >= maxNoiseNonce) {
      throw const NoiseException(
        NoiseErrorCode.nonceExhausted,
        'Noise nonce reached 0x7fffffffffffffff limit; session must reconnect.',
      );
    }
    final nonceBytes = Uint8List(12);
    final bd = ByteData.sublistView(nonceBytes);
    bd.setUint32(4, _nonce & 0xffffffff, Endian.little);
    bd.setUint32(8, (_nonce >>> 32) & 0xffffffff, Endian.little);
    return nonceBytes;
  }
}

final class _SymmetricState {
  _SymmetricState._(this._ck, this._h);

  final _CipherState _cipher = _CipherState();
  Uint8List _ck;
  Uint8List _h;

  static Future<_SymmetricState> initialize({
    required String protocolName,
    required List<int> prologue,
  }) async {
    final nameBytes = utf8.encode(protocolName);
    final Uint8List h;
    if (nameBytes.length <= 32) {
      h = Uint8List(32)..setRange(0, nameBytes.length, nameBytes);
    } else {
      h = Uint8List.fromList((await _sha256.hash(nameBytes)).bytes);
    }
    final state = _SymmetricState._(Uint8List.fromList(h), h);
    await state.mixHash(prologue);
    return state;
  }

  Future<void> mixKey(List<int> inputKeyMaterial) async {
    final (nextCk, tempK) = await _hkdf2(_ck, inputKeyMaterial);
    _ck = nextCk;
    _cipher.initializeKey(tempK);
  }

  Future<void> mixHash(List<int> data) async {
    final combined = Uint8List(_h.length + data.length)
      ..setRange(0, _h.length, _h)
      ..setRange(_h.length, _h.length + data.length, data);
    _h = Uint8List.fromList((await _sha256.hash(combined)).bytes);
  }

  Future<Uint8List> encryptAndHash(List<int> plaintext) async {
    final ciphertext = await _cipher.encryptWithAd(_h, plaintext);
    await mixHash(ciphertext);
    return ciphertext;
  }

  Future<Uint8List> decryptAndHash(List<int> ciphertext) async {
    final plaintext = await _cipher.decryptWithAd(_h, ciphertext);
    await mixHash(ciphertext);
    return plaintext;
  }

  Future<(_CipherState, _CipherState)> split() async {
    final (tempK1, tempK2) = await _hkdf2(_ck, const <int>[]);
    final c1 = _CipherState()..initializeKey(tempK1);
    final c2 = _CipherState()..initializeKey(tempK2);
    return (c1, c2);
  }
}

Future<Uint8List> _dh(NoiseStaticKeyPair local, NoisePublicKey remote) async {
  final keyPair = await _x25519.newKeyPairFromSeed(local._privateBytes);
  final shared = await _x25519.sharedSecretKey(
    keyPair: keyPair,
    remotePublicKey: remote._toCryptoPublicKey(),
  );
  final bytes = Uint8List.fromList(await shared.extractBytes());
  if (bytes.length != ProtocolConstants.staticKeyBytes ||
      _isAllZeroConstantTime(bytes)) {
    throw const NoiseException(
      NoiseErrorCode.weakKey,
      'X25519 DH produced an all-zero shared secret.',
    );
  }
  return bytes;
}

Future<(Uint8List, Uint8List)> _hkdf2(
  List<int> chainingKey,
  List<int> inputKeyMaterial,
) async {
  final tempKeyMac = await _hmacSha256.calculateMac(
    inputKeyMaterial,
    secretKey: SecretKey(chainingKey),
  );
  final tempKey = SecretKey(tempKeyMac.bytes);

  final out1Mac = await _hmacSha256.calculateMac(const <int>[
    0x01,
  ], secretKey: tempKey);
  final out1 = Uint8List.fromList(out1Mac.bytes);

  final input2 = Uint8List(out1.length + 1)
    ..setRange(0, out1.length, out1)
    ..[out1.length] = 0x02;
  final out2Mac = await _hmacSha256.calculateMac(input2, secretKey: tempKey);
  final out2 = Uint8List.fromList(out2Mac.bytes);

  return (out1, out2);
}

bool _isAllZeroConstantTime(List<int> bytes) {
  var acc = 0;
  for (var i = 0; i < bytes.length; i++) {
    acc |= bytes[i];
  }
  return acc == 0;
}

bool _constantTimeBytesEqual(List<int> a, List<int> b) {
  if (a.length != b.length) {
    return false;
  }
  var diff = 0;
  for (var i = 0; i < a.length; i++) {
    diff |= a[i] ^ b[i];
  }
  return diff == 0;
}
