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
    this.hostId,
    required this.kbId,
    required this.relPath,
    required this.detail,
    required this.cachedAtIso,
  });

  factory KbCachedNote.fromJson(Map<String, Object?> json) {
    return KbCachedNote(
      hostId: json['hostId'] as String?,
      kbId: json['kbId'] as String? ?? '',
      relPath: json['relPath'] as String? ?? '',
      detail: KbNoteDetail.fromJson(
        (json['detail'] as Map<Object?, Object?>).cast<String, Object?>(),
      ),
      cachedAtIso: json['cachedAtIso'] as String? ?? '',
    );
  }

  final HostId? hostId;
  final KbId kbId;
  final String relPath;
  final KbNoteDetail detail;
  final String cachedAtIso;

  Map<String, Object?> toJson() => <String, Object?>{
    if (hostId != null) 'hostId': hostId,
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

typedef _NoteLocation = (HostId?, KbId, String);

/// All host views share a single serial queue per file. The caller binds a
/// host before awaiting a request, so a late reply never changes ownership.
final class _OfflineFiles {
  _OfflineFiles(this.store, this.maxRecentNotes, this.clock);
  final KbLocalStore store;
  final int maxRecentNotes;
  final DateTime Function() clock;
  final recent = <_NoteLocation, KbCachedNote>{};
  final kbs = <HostId, List<KbSummary>>{};
  final trees = <String, List<KbTreeNode>>{};
  final drafts = <_NoteLocation, KbPendingDraft>{};
  final unreadableRecords = <Object?>[];
  final notices = <_NoteLocation, KbConflictCopyNotice>{};
  bool hydrated = false;
  bool draftReadFailed = false;
  Future<void>? hydration;
  Future<void> draftWrites = Future.value();
  Future<void>? cacheWrites;
}

/// A host-scoped view of the shared offline files. Pre-host snapshots
/// remain in their unassigned namespace and are never sent to a host.
final class KbOfflineCache {
  KbOfflineCache({
    required KbLocalStore store,
    int maxRecentNotes = kDefaultKbOfflineRecentNotesCap,
    DateTime Function()? clock,
  }) : _files = _OfflineFiles(store, maxRecentNotes, clock ?? DateTime.now),
       hostId = null;

  KbOfflineCache._(this._files, this.hostId);
  final _OfflineFiles _files;
  final HostId? hostId;
  KbOfflineCache forHost(HostId? owner) =>
      owner == hostId ? this : KbOfflineCache._(_files, owner);
  static const String _cacheKey = 'kb_offline_cache_v1';
  static const String _draftsKey = kbPendingDraftsStorageKey;
  KbLocalStore get store => _files.store;
  bool get isHydrated => _files.hydrated;
  bool get draftReadFailed => _files.draftReadFailed;
  bool get hasDamagedRecords => _files.unreadableRecords.isNotEmpty;
  int get cachedNoteCount =>
      _files.recent.values.where((n) => n.hostId == hostId).length;
  List<KbCachedNote> get recentNotesNewestFirst => _files.recent.values
      .where((n) => n.hostId == hostId)
      .toList(growable: false)
      .reversed
      .toList();
  Map<String, KbPendingDraft> get pendingDrafts => Map.unmodifiable({
    for (final draft in _files.drafts.values)
      if (draft.hostId == hostId) draft.key: draft,
  });
  static String noteKeyFor(KbId kbId, String relPath) => '$kbId::$relPath';
  _NoteLocation _key(KbId id, String path) => (hostId, id, path);
  String _treeKey(KbId id) => jsonEncode([hostId, id]);

  Future<void> hydrate() {
    if (_files.hydrated) {
      return Future<void>.value();
    }
    final inFlight = _files.hydration;
    if (inFlight != null) {
      return inFlight;
    }
    final future = _hydrateImpl();
    _files.hydration = future;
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
                    _files.recent[(entry.hostId, entry.kbId, entry.relPath)] =
                        entry;
                  }
                }
              }
            }
            final notices = decoded['conflictCopies'];
            if (notices is List<Object?>) {
              for (final entry in notices) {
                if (entry case {
                  'hostId': final String owner,
                  'kbId': final String kb,
                  'original': final String original,
                  'copy': final String copy,
                  'created': final String created,
                }) {
                  _files.notices[(owner, kb, copy)] = KbConflictCopyNotice(
                    kbId: kb,
                    originalRelPath: original,
                    conflictCopyRelPath: copy,
                    createdAtIso: created,
                  );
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
                  _files.kbs[e.key] = list;
                }
              }
            }
            final treesMap = decoded['treesByOwner'] ?? decoded['treesByKb'];
            if (treesMap is Map<String, Object?>) {
              for (final e in treesMap.entries) {
                if (e.value is List<Object?>) {
                  final list = <KbTreeNode>[];
                  for (final nodeItem in e.value! as List<Object?>) {
                    if (nodeItem is Map<String, Object?>) {
                      list.add(KbTreeNode.fromJson(nodeItem));
                    }
                  }
                  _files.trees[decoded.containsKey('treesByOwner')
                          ? e.key
                          : jsonEncode([null, e.key])] =
                      list;
                }
              }
            }
          }
        } catch (_) {
          _files.recent.clear();
        }
      }

      try {
        await _loadDrafts();
      } catch (_) {
        // Reads of notes must still work. No writer can replace a queue
        // that failed to load, even if the next write is for another host.
        _files.draftReadFailed = true;
      }
      _files.hydrated = true;
    } finally {
      _files.hydration = null;
    }
  }

  Future<void> _loadDrafts() async {
    final raw = await store.readJsonString(_draftsKey);
    final decoded = raw == null ? const <Object?>[] : jsonDecode(raw);
    if (decoded is! List<Object?>) throw const FormatException('无法读取离线草稿列表');
    final drafts = <_NoteLocation, KbPendingDraft>{};
    final damaged = <Object?>[];
    for (final item in decoded) {
      try {
        if (item is! Map<String, Object?>) throw const FormatException();
        final d = KbPendingDraft.fromJson(item);
        if (d.kbId.isEmpty ||
            d.relPath.isEmpty ||
            item['baseRevision'] is! int ||
            (d.rawContent == null &&
                d.body == null &&
                d.properties == null &&
                d.noteType == null)) {
          throw const FormatException();
        }
        final key = (d.hostId, d.kbId, d.relPath);
        if (drafts.containsKey(key)) {
          damaged.add(item);
          continue;
        }
        drafts[key] = d;
      } catch (_) {
        damaged.add(item);
      }
    }
    _files.drafts
      ..clear()
      ..addAll(drafts);
    _files.unreadableRecords
      ..clear()
      ..addAll(damaged);
    _files.draftReadFailed = false;
  }

  Future<void> cacheNote(KbId kbId, KbNoteDetail detail) async {
    await hydrate();
    final key = _key(kbId, detail.summary.relPath);
    _files.recent.remove(key);
    _files.recent[key] = KbCachedNote(
      hostId: hostId,
      kbId: kbId,
      relPath: detail.summary.relPath,
      detail: detail,
      cachedAtIso: _files.clock().toUtc().toIso8601String(),
    );
    while (_files.recent.length > _files.maxRecentNotes &&
        _files.recent.isNotEmpty) {
      _files.recent.remove(_files.recent.keys.first);
    }
    await _persistCache();
  }

  KbCachedNote? readCachedNote(KbId kbId, String relPath) {
    final key = _key(kbId, relPath);
    final found = _files.recent.remove(key);
    if (found == null) {
      return null;
    }
    _files.recent[key] = found;
    return found;
  }

  Future<void> removeCachedNote(KbId kbId, String relPath) async {
    await hydrate();
    if (_files.recent.remove(_key(kbId, relPath)) != null) {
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
            inboxDir: kb.inboxDir,
            trashRetentionDays: kb.trashRetentionDays,
            updatedAt: kb.updatedAt,
          ),
        )
        .toList(growable: false);
    _files.kbs[hostId] = sanitized;
    await _persistCache();
  }

  List<KbSummary> readCachedKbsForHost(HostId hostId) =>
      List<KbSummary>.unmodifiable(_files.kbs[hostId] ?? const <KbSummary>[]);

  Future<void> cacheTreeForKb(KbId kbId, List<KbTreeNode> nodes) async {
    await hydrate();
    _files.trees[_treeKey(kbId)] = List<KbTreeNode>.unmodifiable(nodes);
    await _persistCache();
  }

  List<KbTreeNode> readCachedTreeForKb(KbId kbId) =>
      List<KbTreeNode>.unmodifiable(
        _files.trees[_treeKey(kbId)] ?? const <KbTreeNode>[],
      );

  Future<void> enqueueDraft(
    KbPendingDraft draft, {
    KbPendingDraft? expected,
  }) async {
    if (hostId != null && draft.hostId != hostId) {
      throw StateError('离线草稿与当前主机不匹配');
    }
    await hydrate();
    final key = (draft.hostId, draft.kbId, draft.relPath);
    await _writeDrafts((next) {
      if (expected == null || identical(next[key], expected)) {
        next[key] = draft;
      }
    });
  }

  KbPendingDraft? getDraft(KbId kbId, String relPath) =>
      _files.drafts[_key(kbId, relPath)];

  Future<void> removeDraft(
    KbId kbId,
    String relPath, {
    KbPendingDraft? expected,
  }) async {
    await hydrate();
    final key = _key(kbId, relPath);
    await _writeDrafts((next) {
      if (expected == null || identical(next[key], expected)) next.remove(key);
    });
  }

  List<KbConflictCopyNotice> get conflictCopies => List.unmodifiable(
    _files.notices.entries.where((e) => e.key.$1 == hostId).map((e) => e.value),
  );
  Future<void> rememberConflict(KbConflictCopyNotice notice) async {
    await hydrate();
    if (hostId == null) return;
    _files.notices[_key(notice.kbId, notice.conflictCopyRelPath)] = notice;
    await _persistCache();
  }

  Future<void> dismissConflict(KbConflictCopyNotice notice) async {
    await hydrate();
    final key = _key(notice.kbId, notice.conflictCopyRelPath);
    if (identical(_files.notices[key], notice)) {
      _files.notices.remove(key);
      try {
        await _persistCache();
      } catch (_) {
        _files.notices.putIfAbsent(key, () => notice);
        rethrow;
      }
    }
  }

  /// Drop replaceable snapshots, keeping pending drafts, unresolved copies
  /// and the catalog needed to locate the library without a connection.
  Future<void> clearReadCache() async {
    await hydrate();
    await _files.draftWrites;
    if (draftReadFailed || hasDamagedRecords) throw StateError('请先恢复无法读取的草稿。');
    final saved = Map.of(_files.recent);
    _files.recent.removeWhere(
      (key, _) =>
          key.$1 == hostId &&
          !_files.drafts.containsKey(key) &&
          !_files.notices.containsKey(key),
    );
    try {
      await _persistCache();
    } catch (_) {
      for (final entry in saved.entries) {
        _files.recent.putIfAbsent(entry.key, () => entry.value);
      }
      rethrow;
    }
  }

  Future<void> clearAll() async {
    final inFlight = _files.hydration;
    if (inFlight != null) {
      try {
        await inFlight;
      } catch (_) {}
    }
    await _files.draftWrites;
    await _files.cacheWrites;
    _files.unreadableRecords.clear();
    _files.draftReadFailed = false;
    _files.recent.clear();
    _files.notices.clear();
    _files.kbs.clear();
    _files.trees.clear();
    _files.drafts.clear();
    _files.hydrated = true;
    await store.deleteKey(_cacheKey);
    await store.deleteKey(_draftsKey);
  }

  Future<void> _persistCache() async {
    final payload = <String, Object?>{
      'recentNotes': _files.recent.values.map((n) => n.toJson()).toList(),
      'conflictCopies': [
        for (final e in _files.notices.entries)
          {
            'hostId': e.key.$1,
            'kbId': e.value.kbId,
            'original': e.value.originalRelPath,
            'copy': e.value.conflictCopyRelPath,
            'created': e.value.createdAtIso,
          },
      ],
      'kbsByHost': <String, Object?>{
        for (final entry in _files.kbs.entries)
          entry.key: entry.value.map((k) => k.toJson()).toList(),
      },
      'treesByOwner': <String, Object?>{
        for (final entry in _files.trees.entries)
          entry.key: entry.value.map((n) => n.toJson()).toList(),
      },
    };
    final length = _files.recent.values.fold<int>(
      0,
      (total, note) => total + note.detail.rawContent.length,
    );
    final preceding = _files.cacheWrites;
    Future<void> persist() async {
      if (preceding != null) {
        try {
          await preceding;
        } catch (_) {
          /* a fresh snapshot supersedes it */
        }
      }
      await store.writeSnapshot(_cacheKey, payload, textLength: length);
    }

    final write = persist();
    _files.cacheWrites = write;
    try {
      await write;
    } finally {
      if (identical(_files.cacheWrites, write)) _files.cacheWrites = null;
    }
  }

  // All tabs share one file. Serialize the complete read-modify-write, publish
  // only committed drafts, and let a later retry proceed after a disk error.
  Future<void> _writeDrafts(
    void Function(Map<_NoteLocation, KbPendingDraft>) edit,
  ) {
    final write = _files.draftWrites.then((_) async {
      if (_files.draftReadFailed) await _loadDrafts();
      final next = Map.of(_files.drafts);
      edit(next);
      if (next.length == _files.drafts.length &&
          next.entries.every((e) => identical(e.value, _files.drafts[e.key]))) {
        return;
      }
      await store.writeSnapshot(
        _draftsKey,
        [
          ...next.values.map((draft) => draft.toJson()),
          ..._files.unreadableRecords,
        ],
        textLength: next.values.fold<int>(
          0,
          (n, draft) => n + (draft.rawContent?.length ?? 0),
        ),
      );
      _files.drafts
        ..clear()
        ..addAll(next);
    });
    _files.draftWrites = write.catchError((Object _) {});
    return write;
  }
}
