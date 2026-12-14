import 'dart:collection';
import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import 'kb_local_store.dart';

/// Default Mobile asset LRU cache cap (200 MiB per RFC §5.3).
const int kDefaultKbAssetCacheMaxBytes = 200 * 1024 * 1024;

/// Default in-memory hot buffer cap for rapid image rendering (16 MiB).
const int kDefaultKbAssetMemoryMaxBytes = 16 * 1024 * 1024;

/// Metadata record for one SHA-256 addressed asset entry in [KbAssetLruCache].
final class KbCachedAssetMeta {
  const KbCachedAssetMeta({
    required this.sha256,
    required this.mimeType,
    required this.byteSize,
    required this.lastAccessMs,
  });

  factory KbCachedAssetMeta.fromJson(Map<String, Object?> json) {
    return KbCachedAssetMeta(
      sha256: (json['sha256'] as String? ?? '').toLowerCase(),
      mimeType: json['mimeType'] as String? ?? 'application/octet-stream',
      byteSize: (json['byteSize'] as num?)?.toInt() ?? 0,
      lastAccessMs: (json['lastAccessMs'] as num?)?.toInt() ?? 0,
    );
  }

  final String sha256;
  final String mimeType;
  final int byteSize;
  final int lastAccessMs;

  KbCachedAssetMeta copyWith({int? lastAccessMs}) {
    return KbCachedAssetMeta(
      sha256: sha256,
      mimeType: mimeType,
      byteSize: byteSize,
      lastAccessMs: lastAccessMs ?? this.lastAccessMs,
    );
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'sha256': sha256,
    'mimeType': mimeType,
    'byteSize': byteSize,
    'lastAccessMs': lastAccessMs,
  };
}

/// Content-addressed SHA-256 LRU cache for Knowledge Base binary/media assets
/// transferred over 32 KiB chunks (`kb.asset.readChunk` / `kb.asset.uploadChunk`).
///
/// Guarantees:
/// - Total persisted cache footprint never exceeds [maxBytes] (default 200 MiB).
/// - Accessing an entry promotes it to MRU so least-recently-used blobs are
///   evicted first when inserting new assets.
/// - Tracks `(kbId, relPath) -> sha256` so subsequent reads pass
///   `ifNoneMatchSha256` and skip redundant downloads on `notModified: true`.
final class KbAssetLruCache {
  KbAssetLruCache({
    required this.store,
    this.maxBytes = kDefaultKbAssetCacheMaxBytes,
    this.inMemoryMaxBytes = kDefaultKbAssetMemoryMaxBytes,
    DateTime Function()? clock,
  }) : _clock = clock ?? DateTime.now;

  static const String _indexKey = 'kb_asset_lru_index_v1';
  static const String _bucket = 'assets';

  final KbLocalStore store;
  final int maxBytes;
  final int inMemoryMaxBytes;
  final DateTime Function() _clock;

  /// Ordered oldest (LRU) -> newest (MRU).
  final LinkedHashMap<String, KbCachedAssetMeta> _entries =
      LinkedHashMap<String, KbCachedAssetMeta>();

  /// Hot in-memory binary mirror ordered LRU -> MRU.
  final LinkedHashMap<String, Uint8List> _memBytes =
      LinkedHashMap<String, Uint8List>();

  /// Host, library and relative path mapped to a content digest.
  final Map<String, String> _pathToSha = <String, String>{};

  int _totalBytes = 0;
  int _memTotalBytes = 0;
  bool _hydrated = false;
  Future<void>? _hydrateFuture;

  int get totalBytes => _totalBytes;
  int get entryCount => _entries.length;
  bool get isHydrated => _hydrated;

  /// Ordered list of cached SHA-256 digests from least-recently-used to most-recently-used.
  List<String> get lruOrderSha256 => List<String>.unmodifiable(_entries.keys);

  static String _pathKey(KbId kbId, String relPath, HostId? hostId) =>
      jsonEncode([hostId, kbId, relPath]);
  static String _blobName(String sha256) => '${sha256.toLowerCase()}.bin';

  /// Hydrates the persisted LRU index from [KbLocalStore].
  Future<void> hydrate() {
    if (_hydrated) {
      return Future<void>.value();
    }
    final inFlight = _hydrateFuture;
    if (inFlight != null) {
      return inFlight;
    }
    final future = _hydrateImpl();
    _hydrateFuture = future;
    return future;
  }

  Future<void> _hydrateImpl() async {
    try {
      final raw = await store.readJsonString(_indexKey);
      if (raw != null && raw.isNotEmpty) {
        try {
          final decoded = jsonDecode(raw);
          if (decoded is Map<String, Object?>) {
            _entries.clear();
            _pathToSha.clear();
            _totalBytes = 0;

            final entriesRaw = decoded['entries'];
            if (entriesRaw is List<Object?>) {
              for (final item in entriesRaw) {
                if (item is Map<String, Object?>) {
                  final meta = KbCachedAssetMeta.fromJson(item);
                  if (meta.sha256.isNotEmpty && meta.byteSize >= 0) {
                    _entries[meta.sha256] = meta;
                    _totalBytes += meta.byteSize;
                  }
                }
              }
            }

            final pathsRaw = decoded['pathToSha'];
            if (pathsRaw is Map<String, Object?>) {
              for (final entry in pathsRaw.entries) {
                final sha = entry.value;
                if (sha is String && _entries.containsKey(sha.toLowerCase())) {
                  _pathToSha[entry.key] = sha.toLowerCase();
                }
              }
            }
            await _evictIfNeeded();
          }
        } catch (_) {
          _entries.clear();
          _pathToSha.clear();
          _totalBytes = 0;
        }
      }
      _hydrated = true;
    } finally {
      _hydrateFuture = null;
    }
  }

  /// Returns the cached lowercase SHA-256 digest last seen for `(kbId, relPath)`,
  /// or `null` if unknown or evicted.
  String? cachedShaForPath(KbId kbId, String relPath, {HostId? hostId}) {
    final sha = _pathToSha[_pathKey(kbId, relPath, hostId)];
    if (sha == null || !_entries.containsKey(sha)) {
      return null;
    }
    return sha;
  }

  /// Returns metadata for [sha256] without touching LRU order.
  KbCachedAssetMeta? peekMeta(String sha256) => _entries[sha256.toLowerCase()];

  /// Synchronous hot memory hit for immediate image decoding when already warm.
  Uint8List? peekMemoryByPath(KbId kbId, String relPath, {HostId? hostId}) {
    final sha = cachedShaForPath(kbId, relPath, hostId: hostId);
    if (sha == null) {
      return null;
    }
    return _memBytes[sha];
  }

  /// Reads an asset payload by [sha256], promoting it to MRU if present.
  Future<Uint8List?> getBySha256(String sha256) async {
    await hydrate();
    final normalized = sha256.toLowerCase();
    final existing = _entries[normalized];
    if (existing == null) {
      return null;
    }

    Uint8List? bytes = _memBytes.remove(normalized);
    if (bytes != null) {
      _memBytes[normalized] = bytes;
    } else {
      bytes = await store.readBinary(_bucket, _blobName(normalized));
      if (bytes == null) {
        await _removeEntry(normalized);
        await _persistIndex();
        return null;
      }
      _putMemory(normalized, bytes);
    }

    _promote(normalized, existing);
    await _persistIndex();
    return bytes;
  }

  /// Reads an asset payload by `(kbId, relPath)` if currently cached.
  Future<Uint8List?> getByPath(
    KbId kbId,
    String relPath, {
    HostId? hostId,
  }) async {
    await hydrate();
    final sha = cachedShaForPath(kbId, relPath, hostId: hostId);
    if (sha == null) {
      return null;
    }
    return getBySha256(sha);
  }

  /// Inserts or refreshes an asset keyed by [sha256] and associates `(kbId, relPath)`.
  ///
  /// Evicts least-recently-used entries until `totalBytes <= maxBytes`.
  /// Returns `true` if stored in the cache, or `false` if the single payload
  /// exceeds [maxBytes] and cannot fit.
  Future<bool> put({
    required KbId kbId,
    HostId? hostId,
    required String relPath,
    required String sha256,
    required String mimeType,
    required Uint8List bytes,
  }) async {
    await hydrate();
    final normalized = sha256.toLowerCase();
    final byteSize = bytes.length;
    if (maxBytes <= 0 || byteSize > maxBytes) {
      return false;
    }

    final existing = _entries.remove(normalized);
    if (existing != null) {
      _totalBytes -= existing.byteSize;
    }

    final nowMs = _clock().millisecondsSinceEpoch;
    final meta = KbCachedAssetMeta(
      sha256: normalized,
      mimeType: mimeType,
      byteSize: byteSize,
      lastAccessMs: nowMs,
    );
    _entries[normalized] = meta;
    _totalBytes += byteSize;
    _pathToSha[_pathKey(kbId, relPath, hostId)] = normalized;

    await store.writeBinary(_bucket, _blobName(normalized), bytes);
    _putMemory(normalized, bytes);
    await _evictIfNeeded();
    await _persistIndex();
    return true;
  }

  /// Records `(kbId, relPath) -> sha256` after a `notModified: true` response
  /// and refreshes LRU recency.
  Future<void> touchPath({
    required KbId kbId,
    HostId? hostId,
    required String relPath,
    required String sha256,
  }) async {
    await hydrate();
    final normalized = sha256.toLowerCase();
    final existing = _entries[normalized];
    if (existing == null) {
      return;
    }
    _pathToSha[_pathKey(kbId, relPath, hostId)] = normalized;
    _promote(normalized, existing);
    await _persistIndex();
  }

  /// Clears all cached asset blobs and metadata.
  Future<void> clear() async {
    final inFlight = _hydrateFuture;
    if (inFlight != null) {
      try {
        await inFlight;
      } catch (_) {}
    }
    _entries.clear();
    _memBytes.clear();
    _pathToSha.clear();
    _totalBytes = 0;
    _memTotalBytes = 0;
    _hydrated = true;
    await store.clearBucket(_bucket);
    await store.deleteKey(_indexKey);
  }

  void _promote(String sha256, KbCachedAssetMeta meta) {
    _entries.remove(sha256);
    _entries[sha256] = meta.copyWith(
      lastAccessMs: _clock().millisecondsSinceEpoch,
    );
  }

  void _putMemory(String sha256, Uint8List bytes) {
    if (inMemoryMaxBytes <= 0 || bytes.length > inMemoryMaxBytes) {
      return;
    }
    final prev = _memBytes.remove(sha256);
    if (prev != null) {
      _memTotalBytes -= prev.length;
    }
    _memBytes[sha256] = bytes;
    _memTotalBytes += bytes.length;
    while (_memTotalBytes > inMemoryMaxBytes && _memBytes.isNotEmpty) {
      final oldestKey = _memBytes.keys.first;
      final removed = _memBytes.remove(oldestKey);
      if (removed != null) {
        _memTotalBytes -= removed.length;
      }
    }
  }

  Future<void> _evictIfNeeded() async {
    while (_totalBytes > maxBytes && _entries.isNotEmpty) {
      final oldestSha = _entries.keys.first;
      await _removeEntry(oldestSha);
    }
  }

  Future<void> _removeEntry(String sha256) async {
    final removed = _entries.remove(sha256);
    if (removed != null) {
      _totalBytes -= removed.byteSize;
      if (_totalBytes < 0) {
        _totalBytes = 0;
      }
    }
    final mem = _memBytes.remove(sha256);
    if (mem != null) {
      _memTotalBytes -= mem.length;
      if (_memTotalBytes < 0) {
        _memTotalBytes = 0;
      }
    }
    _pathToSha.removeWhere((_, value) => value == sha256);
    await store.deleteBinary(_bucket, _blobName(sha256));
  }

  Future<void> _persistIndex() async {
    final payload = <String, Object?>{
      'entries': _entries.values.map((e) => e.toJson()).toList(),
      'pathToSha': _pathToSha,
    };
    await store.writeJsonString(_indexKey, jsonEncode(payload));
  }
}
