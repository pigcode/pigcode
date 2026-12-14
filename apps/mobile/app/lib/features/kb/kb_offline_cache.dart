import 'dart:collection';
import 'dart:convert';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import 'kb_local_store.dart';

/// Default maximum number of recently opened notes retained in the lightweight
/// Mobile offline read cache (per RFC §5.3: recent N notes, never a full mirror).
const int kDefaultKbOfflineRecentNotesCap = 50;

/// Builds the canonical conflict-copy relative path per RFC §5.3:
/// `原名 (冲突 YYYY-MM-DD HH-mm).md`, preserving the original folder and `.md`
/// extension (and adding a `-N` tie-breaker if [duplicateIndex] > 1).
String buildKbConflictCopyRelPath(
  String originalRelPath,
  DateTime timestamp, {
  int duplicateIndex = 1,
}) {
  final normalized = originalRelPath.trim().replaceAll('\\', '/');
  final slashIdx = normalized.lastIndexOf('/');
  final folder = slashIdx >= 0 ? normalized.substring(0, slashIdx) : '';
  final fileName = slashIdx >= 0
      ? normalized.substring(slashIdx + 1)
      : normalized;

  final String stem;
  final String ext;
  if (fileName.toLowerCase().endsWith('.md')) {
    stem = fileName.substring(0, fileName.length - 3);
    ext = fileName.substring(fileName.length - 3);
  } else {
    stem = fileName.isEmpty ? '未命名笔记' : fileName;
    ext = '.md';
  }

  final yyyy = timestamp.year.toString().padLeft(4, '0');
  final mm = timestamp.month.toString().padLeft(2, '0');
  final dd = timestamp.day.toString().padLeft(2, '0');
  final hh = timestamp.hour.toString().padLeft(2, '0');
  final min = timestamp.minute.toString().padLeft(2, '0');
  final suffix = duplicateIndex > 1 ? '-$duplicateIndex' : '';
  final copyName = '$stem (冲突 $yyyy-$mm-$dd $hh-$min)$suffix$ext';
  return folder.isEmpty ? copyName : '$folder/$copyName';
}

/// Cached read-only snapshot of a recently opened note for offline viewing.
final class KbCachedNote {
  const KbCachedNote({
    required this.kbId,
    required this.relPath,
    required this.detail,
    required this.cachedAtIso,
  });

  factory KbCachedNote.fromJson(Map<String, Object?> json) {
    return KbCachedNote(
      kbId: json['kbId'] as String? ?? '',
      relPath: json['relPath'] as String? ?? '',
      detail: KbNoteDetail.fromJson(
        (json['detail'] as Map<Object?, Object?>).cast<String, Object?>(),
      ),
      cachedAtIso: json['cachedAtIso'] as String? ?? '',
    );
  }

  final KbId kbId;
  final String relPath;
  final KbNoteDetail detail;
  final String cachedAtIso;

  Map<String, Object?> toJson() => <String, Object?>{
    'kbId': kbId,
    'relPath': relPath,
    'detail': detail.toJson(),
    'cachedAtIso': cachedAtIso,
  };
}

/// Pending note edit queued while Mobile is disconnected from its Host.
///
/// Automatically flushed on reconnect; if the Host rejects with `CONFLICT`,
/// Mobile saves the draft verbatim as `原名 (冲突 YYYY-MM-DD HH-mm).md`.
final class KbPendingDraft {
  const KbPendingDraft({
    this.hostId,
    required this.kbId,
    required this.relPath,
    required this.baseRevision,
    this.baseSha256,
    this.rawContent,
    this.body,
    this.properties,
    this.noteType,
    required this.queuedAtIso,
    this.lastError,
  });

  factory KbPendingDraft.fromJson(Map<String, Object?> json) {
    final propsRaw = json['properties'];
    final hostIdRaw = json['hostId'];
    final hostId = hostIdRaw is String && hostIdRaw.isNotEmpty
        ? hostIdRaw
        : null;
    return KbPendingDraft(
      hostId: hostId,
      kbId: json['kbId'] as String? ?? '',
      relPath: json['relPath'] as String? ?? '',
      baseRevision: (json['baseRevision'] as num?)?.toInt() ?? 0,
      baseSha256: json['baseSha256'] as String?,
      rawContent: json['rawContent'] as String?,
      body: json['body'] as String?,
      properties: propsRaw is Map<Object?, Object?>
          ? propsRaw.cast<String, Object?>()
          : null,
      noteType: json['noteType'] as String?,
      queuedAtIso: json['queuedAtIso'] as String? ?? '',
      lastError: json['lastError'] as String?,
    );
  }

  /// Host identifier that owns this draft (`null` only for legacy cached JSON).
  final HostId? hostId;
  final KbId kbId;
  final String relPath;
  final int baseRevision;
  final String? baseSha256;
  final String? rawContent;
  final String? body;
  final Map<String, Object?>? properties;
  final String? noteType;
  final String queuedAtIso;
  final String? lastError;

  String get key => '$kbId::$relPath';

  KbPendingDraft copyWith({
    HostId? hostId,
    int? baseRevision,
    String? baseSha256,
    String? rawContent,
    String? body,
    Map<String, Object?>? properties,
    String? noteType,
    String? queuedAtIso,
    String? lastError,
    bool clearLastError = false,
  }) {
    return KbPendingDraft(
      hostId: hostId ?? this.hostId,
      kbId: kbId,
      relPath: relPath,
      baseRevision: baseRevision ?? this.baseRevision,
      baseSha256: baseSha256 ?? this.baseSha256,
      rawContent: rawContent ?? this.rawContent,
      body: body ?? this.body,
      properties: properties ?? this.properties,
      noteType: noteType ?? this.noteType,
      queuedAtIso: queuedAtIso ?? this.queuedAtIso,
      lastError: clearLastError ? null : (lastError ?? this.lastError),
    );
  }

  Map<String, Object?> toJson() => <String, Object?>{
    if (hostId != null && hostId!.isNotEmpty) 'hostId': hostId,
    'kbId': kbId,
    'relPath': relPath,
    'baseRevision': baseRevision,
    if (baseSha256 != null) 'baseSha256': baseSha256,
    if (rawContent != null) 'rawContent': rawContent,
    if (body != null) 'body': body,
    if (properties != null) 'properties': properties,
    if (noteType != null) 'noteType': noteType,
    'queuedAtIso': queuedAtIso,
    if (lastError != null) 'lastError': lastError,
  };
}

/// User-facing notice emitted when a queued offline draft hit `CONFLICT` on
/// reconnect and was safely saved as a conflict-copy note with zero data loss.
final class KbConflictCopyNotice {
  const KbConflictCopyNotice({
    required this.kbId,
    required this.originalRelPath,
    required this.conflictCopyRelPath,
    required this.createdAtIso,
  });

  final KbId kbId;
  final String originalRelPath;
  final String conflictCopyRelPath;
  final String createdAtIso;
}

/// Persisted lightweight offline read cache + pending draft queue for Mobile KB.
final class KbOfflineCache {
  KbOfflineCache({
    required this.store,
    this.maxRecentNotes = kDefaultKbOfflineRecentNotesCap,
    DateTime Function()? clock,
  }) : _clock = clock ?? DateTime.now;

  static const String _cacheKey = 'kb_offline_cache_v1';
  static const String _draftsKey = kbPendingDraftsStorageKey;

  final KbLocalStore store;
  final int maxRecentNotes;
  final DateTime Function() _clock;

  /// Ordered LRU -> MRU by `'$kbId::$relPath'`.
  final LinkedHashMap<String, KbCachedNote> _recentNotes =
      LinkedHashMap<String, KbCachedNote>();

  /// Last-known sanitized KB list per host for offline browsing.
  final Map<HostId, List<KbSummary>> _cachedKbsByHost =
      <HostId, List<KbSummary>>{};

  /// Last-known directory tree per KB for offline browsing.
  final Map<KbId, List<KbTreeNode>> _cachedTreesByKb =
      <KbId, List<KbTreeNode>>{};

  /// Pending offline edits keyed by `'$kbId::$relPath'`.
  final LinkedHashMap<String, KbPendingDraft> _pendingDrafts =
      LinkedHashMap<String, KbPendingDraft>();

  bool _hydrated = false;
  Future<void>? _hydrateFuture;
  Future<void> _draftWrites = Future<void>.value();

  bool get isHydrated => _hydrated;
  int get cachedNoteCount => _recentNotes.length;
  List<KbCachedNote> get recentNotesNewestFirst =>
      _recentNotes.values.toList(growable: false).reversed.toList();
  Map<String, KbPendingDraft> get pendingDrafts =>
      Map<String, KbPendingDraft>.unmodifiable(_pendingDrafts);

  static String noteKeyFor(KbId kbId, String relPath) => '$kbId::$relPath';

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
      final rawCache = await store.readJsonString(_cacheKey);
      if (rawCache != null && rawCache.isNotEmpty) {
        try {
          final decoded = jsonDecode(rawCache);
          if (decoded is Map<String, Object?>) {
            final notesList = decoded['recentNotes'];
            if (notesList is List<Object?>) {
              for (final item in notesList) {
                if (item is Map<String, Object?>) {
                  final entry = KbCachedNote.fromJson(item);
                  if (entry.kbId.isNotEmpty && entry.relPath.isNotEmpty) {
                    _recentNotes[noteKeyFor(entry.kbId, entry.relPath)] = entry;
                  }
                }
              }
            }
            final kbsMap = decoded['kbsByHost'];
            if (kbsMap is Map<String, Object?>) {
              for (final e in kbsMap.entries) {
                if (e.value is List<Object?>) {
                  final list = <KbSummary>[];
                  for (final kbItem in e.value! as List<Object?>) {
                    if (kbItem is Map<String, Object?>) {
                      list.add(KbSummary.fromJson(kbItem));
                    }
                  }
                  _cachedKbsByHost[e.key] = list;
                }
              }
            }
            final treesMap = decoded['treesByKb'];
            if (treesMap is Map<String, Object?>) {
              for (final e in treesMap.entries) {
                if (e.value is List<Object?>) {
                  final list = <KbTreeNode>[];
                  for (final nodeItem in e.value! as List<Object?>) {
                    if (nodeItem is Map<String, Object?>) {
                      list.add(KbTreeNode.fromJson(nodeItem));
                    }
                  }
                  _cachedTreesByKb[e.key] = list;
                }
              }
            }
          }
        } catch (_) {
          _recentNotes.clear();
        }
      }

      final rawDrafts = await store.readJsonString(_draftsKey);
      if (rawDrafts != null && rawDrafts.isNotEmpty) {
        try {
          final decoded = jsonDecode(rawDrafts);
          if (decoded is List<Object?>) {
            for (final item in decoded) {
              if (item is Map<String, Object?>) {
                final draft = KbPendingDraft.fromJson(item);
                if (draft.kbId.isNotEmpty && draft.relPath.isNotEmpty) {
                  _pendingDrafts[draft.key] = draft;
                }
              }
            }
          }
        } catch (_) {
          _pendingDrafts.clear();
        }
      }
      _hydrated = true;
    } finally {
      _hydrateFuture = null;
    }
  }

  Future<void> cacheNote(KbId kbId, KbNoteDetail detail) async {
    await hydrate();
    final key = noteKeyFor(kbId, detail.summary.relPath);
    _recentNotes.remove(key);
    _recentNotes[key] = KbCachedNote(
      kbId: kbId,
      relPath: detail.summary.relPath,
      detail: detail,
      cachedAtIso: _clock().toUtc().toIso8601String(),
    );
    while (_recentNotes.length > maxRecentNotes && _recentNotes.isNotEmpty) {
      _recentNotes.remove(_recentNotes.keys.first);
    }
    await _persistCache();
  }

  KbCachedNote? readCachedNote(KbId kbId, String relPath) {
    final key = noteKeyFor(kbId, relPath);
    final found = _recentNotes.remove(key);
    if (found == null) {
      return null;
    }
    _recentNotes[key] = found;
    return found;
  }

  Future<void> removeCachedNote(KbId kbId, String relPath) async {
    await hydrate();
    if (_recentNotes.remove(noteKeyFor(kbId, relPath)) != null) {
      await _persistCache();
    }
  }

  Future<void> cacheKbsForHost(HostId hostId, List<KbSummary> kbs) async {
    await hydrate();
    // Defensively ensure rootPath is NEVER cached on Mobile.
    final sanitized = kbs
        .map(
          (kb) => KbSummary(
            createdAt: kb.createdAt,
            defaultAgentPolicy: kb.defaultAgentPolicy,
            description: kb.description,
            globalEnabled: kb.globalEnabled,
            hasMetaLayer: kb.hasMetaLayer,
            hostId: kb.hostId,
            id: kb.id,
            mountedProjects: kb.mountedProjects,
            name: kb.name,
            noteCount: kb.noteCount,
            rootPath: null,
            trashRetentionDays: kb.trashRetentionDays,
            updatedAt: kb.updatedAt,
          ),
        )
        .toList(growable: false);
    _cachedKbsByHost[hostId] = sanitized;
    await _persistCache();
  }

  List<KbSummary> readCachedKbsForHost(HostId hostId) =>
      List<KbSummary>.unmodifiable(
        _cachedKbsByHost[hostId] ?? const <KbSummary>[],
      );

  Future<void> cacheTreeForKb(KbId kbId, List<KbTreeNode> nodes) async {
    await hydrate();
    _cachedTreesByKb[kbId] = List<KbTreeNode>.unmodifiable(nodes);
    await _persistCache();
  }

  List<KbTreeNode> readCachedTreeForKb(KbId kbId) =>
      List<KbTreeNode>.unmodifiable(
        _cachedTreesByKb[kbId] ?? const <KbTreeNode>[],
      );

  Future<void> enqueueDraft(KbPendingDraft draft) async {
    await hydrate();
    await _writeDrafts((next) => next[draft.key] = draft);
  }

  KbPendingDraft? getDraft(KbId kbId, String relPath) =>
      _pendingDrafts[noteKeyFor(kbId, relPath)];

  Future<void> removeDraft(
    KbId kbId,
    String relPath, {
    KbPendingDraft? expected,
  }) async {
    await hydrate();
    final key = noteKeyFor(kbId, relPath);
    await _writeDrafts((next) {
      if (expected == null || identical(next[key], expected)) next.remove(key);
    });
  }

  Future<void> clearAll() async {
    final inFlight = _hydrateFuture;
    if (inFlight != null) {
      try {
        await inFlight;
      } catch (_) {}
    }
    await _draftWrites;
    _recentNotes.clear();
    _cachedKbsByHost.clear();
    _cachedTreesByKb.clear();
    _pendingDrafts.clear();
    _hydrated = true;
    await store.deleteKey(_cacheKey);
    await store.deleteKey(_draftsKey);
  }

  Future<void> _persistCache() async {
    final payload = <String, Object?>{
      'recentNotes': _recentNotes.values.map((n) => n.toJson()).toList(),
      'kbsByHost': <String, Object?>{
        for (final entry in _cachedKbsByHost.entries)
          entry.key: entry.value.map((k) => k.toJson()).toList(),
      },
      'treesByKb': <String, Object?>{
        for (final entry in _cachedTreesByKb.entries)
          entry.key: entry.value.map((n) => n.toJson()).toList(),
      },
    };
    await store.writeJsonString(_cacheKey, jsonEncode(payload));
  }

  // All tabs share one file. Serialize the complete read-modify-write, publish
  // only committed drafts, and let a later retry proceed after a disk error.
  Future<void> _writeDrafts(void Function(Map<String, KbPendingDraft>) edit) {
    final write = _draftWrites.then((_) async {
      final next = Map.of(_pendingDrafts);
      edit(next);
      if (next.length == _pendingDrafts.length &&
          next.entries.every(
            (e) => identical(e.value, _pendingDrafts[e.key]),
          )) {
        return;
      }
      await store.writeJsonString(_draftsKey, jsonEncode(next.values.toList()));
      _pendingDrafts
        ..clear()
        ..addAll(next);
    });
    _draftWrites = write.catchError((Object _) {});
    return write;
  }
}
