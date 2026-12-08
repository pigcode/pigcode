import 'dart:convert';
import 'dart:math' as math;
import 'dart:typed_data';

/// Pure-Dart SHA-256 digest implementation (FIPS 180-4) with zero native/FFI
/// dependencies, used for chunked KB asset verification and LRU cache keys.
String kbSha256Hex(List<int> data) {
  final digest = _computeSha256(data);
  final out = StringBuffer();
  for (final byte in digest) {
    out.write(byte.toRadixString(16).padLeft(2, '0'));
  }
  return out.toString();
}

/// Computes the lowercase 64-character SHA-256 hex digest of a UTF-8 string.
String kbSha256Utf8(String text) => kbSha256Hex(utf8.encode(text));

final Uint32List _sha256Init = _buildInitialHashWords();
final Uint32List _sha256RoundConstants = _buildRoundConstants();

List<int> _firstNPrimes(int count) {
  final primes = <int>[];
  var candidate = 2;
  while (primes.length < count) {
    var isPrime = true;
    for (final p in primes) {
      if (p * p > candidate) {
        break;
      }
      if (candidate % p == 0) {
        isPrime = false;
        break;
      }
    }
    if (isPrime) {
      primes.add(candidate);
    }
    candidate += 1;
  }
  return primes;
}

int _fractionalWord(double root) {
  final frac = root - root.floorToDouble();
  return (frac * 4294967296.0).floor() & 0xffffffff;
}

Uint32List _buildInitialHashWords() {
  final primes = _firstNPrimes(8);
  final words = Uint32List(8);
  for (var i = 0; i < 8; i++) {
    words[i] = _fractionalWord(math.sqrt(primes[i].toDouble()));
  }
  return words;
}

Uint32List _buildRoundConstants() {
  final primes = _firstNPrimes(64);
  final words = Uint32List(64);
  for (var i = 0; i < 64; i++) {
    words[i] = _fractionalWord(math.pow(primes[i].toDouble(), 1.0 / 3.0).toDouble());
  }
  return words;
}

int _rotr32(int value, int shift) =>
    ((value >>> shift) | ((value << (32 - shift)) & 0xffffffff)) & 0xffffffff;

Uint8List _computeSha256(List<int> message) {
  final len = message.length;
  final totalBlocks = ((len + 9 + 63) ~/ 64);
  final padded = Uint8List(totalBlocks * 64);
  for (var i = 0; i < len; i++) {
    padded[i] = message[i] & 0xff;
  }
  padded[len] = 0x80;

  final bitLen = len * 8;
  final bitLenHigh = (bitLen ~/ 4294967296) & 0xffffffff;
  final bitLenLow = bitLen & 0xffffffff;
  final bd = ByteData.sublistView(padded);
  bd.setUint32(padded.length - 8, bitLenHigh, Endian.big);
  bd.setUint32(padded.length - 4, bitLenLow, Endian.big);

  var h0 = _sha256Init[0];
  var h1 = _sha256Init[1];
  var h2 = _sha256Init[2];
  var h3 = _sha256Init[3];
  var h4 = _sha256Init[4];
  var h5 = _sha256Init[5];
  var h6 = _sha256Init[6];
  var h7 = _sha256Init[7];

  final w = Uint32List(64);

  for (var offset = 0; offset < padded.length; offset += 64) {
    for (var i = 0; i < 16; i++) {
      w[i] = bd.getUint32(offset + i * 4, Endian.big);
    }
    for (var i = 16; i < 64; i++) {
      final s0 = _rotr32(w[i - 15], 7) ^ _rotr32(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      final s1 = _rotr32(w[i - 2], 17) ^ _rotr32(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) & 0xffffffff;
    }

    var a = h0;
    var b = h1;
    var c = h2;
    var d = h3;
    var e = h4;
    var f = h5;
    var g = h6;
    var h = h7;

    for (var i = 0; i < 64; i++) {
      final s1 = _rotr32(e, 6) ^ _rotr32(e, 11) ^ _rotr32(e, 25);
      final ch = (e & f) ^ ((~e & 0xffffffff) & g);
      final temp1 = (h + s1 + ch + _sha256RoundConstants[i] + w[i]) & 0xffffffff;
      final s0 = _rotr32(a, 2) ^ _rotr32(a, 13) ^ _rotr32(a, 22);
      final maj = (a & b) ^ (a & c) ^ (b & c);
      final temp2 = (s0 + maj) & 0xffffffff;

      h = g;
      g = f;
      f = e;
      e = (d + temp1) & 0xffffffff;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) & 0xffffffff;
    }

    h0 = (h0 + a) & 0xffffffff;
    h1 = (h1 + b) & 0xffffffff;
    h2 = (h2 + c) & 0xffffffff;
    h3 = (h3 + d) & 0xffffffff;
    h4 = (h4 + e) & 0xffffffff;
    h5 = (h5 + f) & 0xffffffff;
    h6 = (h6 + g) & 0xffffffff;
    h7 = (h7 + h) & 0xffffffff;
  }

  final result = Uint8List(32);
  final outBd = ByteData.sublistView(result);
  outBd.setUint32(0, h0, Endian.big);
  outBd.setUint32(4, h1, Endian.big);
  outBd.setUint32(8, h2, Endian.big);
  outBd.setUint32(12, h3, Endian.big);
  outBd.setUint32(16, h4, Endian.big);
  outBd.setUint32(20, h5, Endian.big);
  outBd.setUint32(24, h6, Endian.big);
  outBd.setUint32(28, h7, Endian.big);
  return result;
}
