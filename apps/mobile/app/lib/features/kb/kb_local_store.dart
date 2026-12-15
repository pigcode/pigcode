import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:path_provider/path_provider.dart';

const String kbPersonalStorageKey = 'kb_personal_v1';
const String kbPendingDraftsStorageKey = 'kb_pending_drafts_v1';

/// Pure-Dart local persistence abstraction for Mobile Knowledge Base offline
/// note snapshots, pending drafts, and SHA-256 chunked asset binaries.
abstract interface class KbLocalStore {
  Future<String?> readJsonString(String key);

  Future<void> writeJsonString(String key, String value);

  Future<void> deleteKey(String key);

  Future<Uint8List?> readBinary(String bucket, String fileName);

  Future<void> writeBinary(String bucket, String fileName, Uint8List bytes);

  Future<void> deleteBinary(String bucket, String fileName);

  Future<void> clearBucket(String bucket);
}

/// Keep JSON serialization and UTF-8 encoding of large notes off the editor
/// isolate. The caller already serializes writes per file and awaits commit.
extension KbSnapshotWrites on KbLocalStore {
  Future<void> writeSnapshot(
    String key,
    Object data, {
    required int textLength,
  }) {
    final disk = this;
    if (textLength >= 64 * 1024 && disk is FileSystemKbLocalStore) {
      return disk._write(key, (path) => _encodeOnWorker(path, data));
    }
    return writeJsonString(key, jsonEncode(data));
  }
}

// Pass just a path and the immutable JSON payload to the worker, never
// the store (which also owns path-provider futures on the root isolate).
Future<void> _encodeOnWorker(String path, Object payload) => Isolate.run(
  () => _replaceJson(path, jsonEncode(payload)),
  debugName: 'kb-json',
);

Future<void> _replaceJson(String path, String value) async {
  final tmp = File('$path.tmp');
  await tmp.writeAsString(value, flush: true);
  await tmp.rename(path);
}

/// Deterministic zero-I/O [KbLocalStore] for unit/widget tests and fallback.
final class InMemoryKbLocalStore implements KbLocalStore {
  final Map<String, String> jsonEntries = <String, String>{};
  final Map<String, Map<String, Uint8List>> binaryBuckets =
      <String, Map<String, Uint8List>>{};

  @override
  Future<String?> readJsonString(String key) async => jsonEntries[key];

  @override
  Future<void> writeJsonString(String key, String value) async {
    jsonEntries[key] = value;
  }

  @override
  Future<void> deleteKey(String key) async {
    jsonEntries.remove(key);
  }

  @override
  Future<Uint8List?> readBinary(String bucket, String fileName) async {
    final bytes = binaryBuckets[bucket]?[fileName];
    return bytes == null ? null : Uint8List.fromList(bytes);
  }

  @override
  Future<void> writeBinary(
    String bucket,
    String fileName,
    Uint8List bytes,
  ) async {
    binaryBuckets.putIfAbsent(bucket, () => <String, Uint8List>{})[fileName] =
        Uint8List.fromList(bytes);
  }

  @override
  Future<void> deleteBinary(String bucket, String fileName) async {
    binaryBuckets[bucket]?.remove(fileName);
  }

  @override
  Future<void> clearBucket(String bucket) async {
    binaryBuckets.remove(bucket);
  }
}

/// Pure `dart:io` filesystem-backed [KbLocalStore] persisting under the mobile
/// sandbox's Application Support directory. Never place drafts in cache on mobile.
final class FileSystemKbLocalStore implements KbLocalStore {
  FileSystemKbLocalStore({Directory? baseDirectory, this._legacyDirectory})
    : _baseDirectoryOverride = baseDirectory;

  final Directory? _legacyDirectory;

  final Directory? _baseDirectoryOverride;
  Future<Directory>? _root;

  static final RegExp _safeSegment = RegExp(r'[^A-Za-z0-9._-]');

  String _sanitize(String raw) {
    final cleaned = raw.replaceAll(_safeSegment, '_');
    if (cleaned.isEmpty || cleaned == '.' || cleaned == '..') {
      return '_entry';
    }
    return cleaned;
  }

  Future<Directory> _ensureRoot() =>
      _root ??= _resolveRoot().onError<Object>((error, stack) {
        _root = null;
        Error.throwWithStackTrace(error, stack);
      });

  Future<Directory> _resolveRoot() async {
    final Directory dir;
    Directory? legacy = _legacyDirectory;
    if (_baseDirectoryOverride != null) {
      dir = _baseDirectoryOverride;
    } else if (Platform.isAndroid || Platform.isIOS || Platform.isMacOS) {
      final support = await getApplicationSupportDirectory();
      dir = Directory('${support.path}/pigcode_kb_cache');
      // HOME is not guaranteed in iOS apps. Old installations may have
      // fallen back to a purgeable directory even with Keychain available.
      legacy = Directory('${Directory.systemTemp.path}/pigcode_kb_cache');
    } else {
      dir = Directory('${Directory.systemTemp.path}/pigcode_kb_cache');
    }
    if (legacy != null && legacy.path != dir.path && await legacy.exists()) {
      if (!await dir.exists()) {
        await dir.parent.create(recursive: true);
        await legacy.rename(dir.path);
      } else {
        // An already-opened destination wins. Recover each missing draft
        // store independently without overwriting a newer user decision.
        for (final key in [kbPendingDraftsStorageKey, kbPersonalStorageKey]) {
          final old = File('${legacy.path}/meta/$key.json');
          final current = File('${dir.path}/meta/$key.json');
          if (await old.exists() && !await current.exists()) {
            await current.parent.create(recursive: true);
            await old.rename(current.path);
          }
        }
      }
    }
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  Future<File> _jsonFile(String key) async {
    final root = await _ensureRoot();
    final metaDir = Directory('${root.path}/meta');
    if (!await metaDir.exists()) {
      await metaDir.create(recursive: true);
    }
    return File('${metaDir.path}/${_sanitize(key)}.json');
  }

  Future<Directory> _bucketDir(String bucket) async {
    final root = await _ensureRoot();
    final dir = Directory('${root.path}/${_sanitize(bucket)}');
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  @override
  Future<String?> readJsonString(String key) async {
    try {
      final file = await _jsonFile(key);
      return await file.readAsString();
    } on PathNotFoundException {
      return null;
    } catch (_) {
      if (key == kbPendingDraftsStorageKey || key == kbPersonalStorageKey) {
        rethrow;
      }
      return null;
    }
  }

  @override
  Future<void> writeJsonString(String key, String value) =>
      _write(key, (path) => _replaceJson(path, value));

  Future<void> _write(
    String key,
    Future<void> Function(String path) write,
  ) async {
    try {
      final file = await _jsonFile(key);
      await write(file.path);
    } catch (_) {
      // A draft may be the only remaining copy. Its caller must keep the
      // editor open if durable storage is unavailable.
      if (key == kbPendingDraftsStorageKey || key == kbPersonalStorageKey) {
        rethrow;
      }
    }
  }

  @override
  Future<void> deleteKey(String key) async {
    try {
      final file = await _jsonFile(key);
      if (await file.exists()) {
        await file.delete();
      }
    } catch (_) {}
  }

  @override
  Future<Uint8List?> readBinary(String bucket, String fileName) async {
    try {
      final dir = await _bucketDir(bucket);
      final file = File('${dir.path}/${_sanitize(fileName)}');
      if (!await file.exists()) {
        return null;
      }
      return await file.readAsBytes();
    } catch (_) {
      return null;
    }
  }

  @override
  Future<void> writeBinary(
    String bucket,
    String fileName,
    Uint8List bytes,
  ) async {
    try {
      final dir = await _bucketDir(bucket);
      final target = File('${dir.path}/${_sanitize(fileName)}');
      final tmp = File('${target.path}.tmp');
      await tmp.writeAsBytes(bytes, flush: true);
      await tmp.rename(target.path);
    } catch (_) {}
  }

  @override
  Future<void> deleteBinary(String bucket, String fileName) async {
    try {
      final dir = await _bucketDir(bucket);
      final file = File('${dir.path}/${_sanitize(fileName)}');
      if (await file.exists()) {
        await file.delete();
      }
    } catch (_) {}
  }

  @override
  Future<void> clearBucket(String bucket) async {
    try {
      final dir = await _bucketDir(bucket);
      if (await dir.exists()) {
        await dir.delete(recursive: true);
      }
    } catch (_) {}
  }
}
