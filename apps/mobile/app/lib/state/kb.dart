import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import '../features/kb/kb_asset_cache.dart';
import '../features/kb/kb_local_store.dart';
import '../features/kb/kb_offline_cache.dart';
import '../features/kb/kb_sha256.dart';
import '../features/kb_poc/editor_controller.dart';
import 'providers.dart'
    show
        HostConnectionState,
        clockProvider,
        connectionProvider,
        uuidGeneratorProvider;

export '../features/kb/kb_asset_cache.dart';
export '../features/kb/kb_local_store.dart';
export '../features/kb/kb_offline_cache.dart';
export '../features/kb/kb_sha256.dart';

/// Strongly-typed server-to-client real-time Knowledge Base notifications.
sealed class KbNotificationEvent {
  const KbNotificationEvent();
}

final class KbChangedEvent extends KbNotificationEvent {
  const KbChangedEvent(this.params);
  final KbChangedParams params;
}

final class KbNoteChangedEvent extends KbNotificationEvent {
  const KbNoteChangedEvent(this.params);
  final KbNoteChangedParams params;
}

final class KbSchemaChangedEvent extends KbNotificationEvent {
  const KbSchemaChangedEvent(this.params);
  final KbSchemaChangedParams params;
}

/// Strictly mobile-safe `kb.*` JSON-RPC 2.0 client contract.
///
/// SECURITY INVARIANT: Exposes ONLY `shared` (`RpcMethods.mobileAllowed`)
/// methods. None of the 8 `desktop_only` management methods (`kb.create`,
/// `kb.register`, `kb.unregister`, `kb.configure`, `kb.mountProject`,
/// `kb.unmountProject`, `kb.reindex`, `kb.importExternal`) exist on this API.
abstract interface class KbRpcClient {
  Stream<KbNotificationEvent> get notifications;

  Future<KbListResult> listKbs({KbListParams params = const KbListParams()});

  Future<KbTreeResult> tree(KbTreeParams params);

  Future<KbSubscribeResult> subscribe(KbSubscribeParams params);

  Future<KbUnsubscribeResult> unsubscribe(KbUnsubscribeParams params);

  Future<KbNoteReadResult> readNote(KbNoteReadParams params);

  Future<KbNoteCreateResult> createNote(KbNoteCreateParams params);

  Future<KbNoteUpdateResult> updateNote(KbNoteUpdateParams params);

  Future<KbNoteRenameResult> renameNote(KbNoteRenameParams params);

  Future<KbNoteDeleteResult> deleteNote(KbNoteDeleteParams params);

  Future<KbNoteRestoreResult> restoreNote(KbNoteRestoreParams params);

  Future<KbTrashListResult> listTrash(KbTrashListParams params);

  Future<KbTrashPurgeResult> purgeTrash(KbTrashPurgeParams params);

  Future<KbHistoryListResult> listHistory(KbHistoryListParams params);

  Future<KbHistoryDiffResult> diffHistory(KbHistoryDiffParams params);

  Future<KbHistoryRestoreResult> restoreHistory(KbHistoryRestoreParams params);

  Future<KbSearchResult> search(KbSearchParams params);

  Future<KbLinksBacklinksResult> backlinks(KbLinksBacklinksParams params);

  Future<KbLinksOutlinksResult> outlinks(KbLinksOutlinksParams params);

  Future<KbTypeListResult> listTypes(KbTypeListParams params);

  Future<KbTemplateListResult> listTemplates(KbTemplateListParams params);

  Future<KbTemplateApplyResult> applyTemplate(KbTemplateApplyParams params);

  Future<KbDailyOpenResult> openDaily(KbDailyOpenParams params);

  Future<KbBookmarksListResult> listBookmarks(KbBookmarksListParams params);

  Future<KbBookmarksSetResult> setBookmarks(KbBookmarksSetParams params);

  Future<KbAssetUploadChunkResult> uploadAssetChunk(
    KbAssetUploadChunkParams params,
  );

  Future<KbAssetReadChunkResult> readAssetChunk(KbAssetReadChunkParams params);
}

/// Production [KbRpcClient] wired to the live [PigcodeRpcClient] channel over
/// Noise IK LAN / Relay with defense-in-depth mobile method enforcement.
final class PigcodeKbRpcClient implements KbRpcClient {
  PigcodeKbRpcClient(this._rpc) {
    _sub = _rpc.notifications.listen(_onRawNotification);
  }

  final PigcodeRpcClient _rpc;
  final StreamController<KbNotificationEvent> _events =
      StreamController<KbNotificationEvent>.broadcast();
  late final StreamSubscription<RpcNotification> _sub;
  bool _closed = false;

  static final Set<String> _mobileAllowedSet = Set<String>.unmodifiable(
    RpcMethods.mobileAllowed,
  );
  static final Set<String> _desktopOnlySet = Set<String>.unmodifiable(
    DesktopOnlyRpcMethods.all,
  );

  @override
  Stream<KbNotificationEvent> get notifications => _events.stream;

  void _assertMobileAllowed(String method) {
    if (_desktopOnlySet.contains(method) ||
        !_mobileAllowedSet.contains(method)) {
      throw StateError(
        'Mobile KB security violation: forbidden RPC method "$method".',
      );
    }
  }

  Future<T> _invoke<T>(
    String method, {
    Object? params,
    required T Function(Map<String, Object?> json) fromJson,
  }) {
    _assertMobileAllowed(method);
    return _rpc.callTyped<T>(method, params: params, fromJson: fromJson);
  }

  void _onRawNotification(RpcNotification notification) {
    if (_closed || _events.isClosed) {
      return;
    }
    final rawParams = notification.params;
    if (rawParams is! Map<String, Object?>) {
      return;
    }
    try {
      switch (notification.method) {
        case RpcNotifications.kbChanged:
          _events.add(KbChangedEvent(KbChangedParams.fromJson(rawParams)));
        case RpcNotifications.kbNoteChanged:
          _events.add(
            KbNoteChangedEvent(KbNoteChangedParams.fromJson(rawParams)),
          );
        case RpcNotifications.kbSchemaChanged:
          _events.add(
            KbSchemaChangedEvent(KbSchemaChangedParams.fromJson(rawParams)),
          );
      }
    } catch (_) {
      // Ignore malformed/forward-incompatible notification frames.
    }
  }

  Future<void> dispose() async {
    if (_closed) {
      return;
    }
    _closed = true;
    await _sub.cancel();
    if (!_events.isClosed) {
      await _events.close();
    }
  }

  @override
  Future<KbListResult> listKbs({
    KbListParams params = const KbListParams(),
  }) async {
    final res = await _invoke(
      RpcMethods.kbList,
      params: params.toJson(),
      fromJson: KbListResult.fromJson,
    );
    // Defensively guarantee rootPath is always null in Mobile client memory.
    return KbListResult(
      kbs: res.kbs.map(sanitizeKbSummaryForMobile).toList(growable: false),
    );
  }

  @override
  Future<KbTreeResult> tree(KbTreeParams params) => _invoke(
    RpcMethods.kbTree,
    params: params.toJson(),
    fromJson: KbTreeResult.fromJson,
  );

  @override
  Future<KbSubscribeResult> subscribe(KbSubscribeParams params) => _invoke(
    RpcMethods.kbSubscribe,
    params: params.toJson(),
    fromJson: KbSubscribeResult.fromJson,
  );

  @override
  Future<KbUnsubscribeResult> unsubscribe(KbUnsubscribeParams params) =>
      _invoke(
        RpcMethods.kbUnsubscribe,
        params: params.toJson(),
        fromJson: KbUnsubscribeResult.fromJson,
      );

  @override
  Future<KbNoteReadResult> readNote(KbNoteReadParams params) => _invoke(
    RpcMethods.kbNoteRead,
    params: params.toJson(),
    fromJson: KbNoteReadResult.fromJson,
  );

  @override
  Future<KbNoteCreateResult> createNote(KbNoteCreateParams params) => _invoke(
    RpcMethods.kbNoteCreate,
    params: params.toJson(),
    fromJson: KbNoteCreateResult.fromJson,
  );

  @override
  Future<KbNoteUpdateResult> updateNote(KbNoteUpdateParams params) => _invoke(
    RpcMethods.kbNoteUpdate,
    params: params.toJson(),
    fromJson: KbNoteUpdateResult.fromJson,
  );

  @override
  Future<KbNoteRenameResult> renameNote(KbNoteRenameParams params) => _invoke(
    RpcMethods.kbNoteRename,
    params: params.toJson(),
    fromJson: KbNoteRenameResult.fromJson,
  );

  @override
  Future<KbNoteDeleteResult> deleteNote(KbNoteDeleteParams params) => _invoke(
    RpcMethods.kbNoteDelete,
    params: params.toJson(),
    fromJson: KbNoteDeleteResult.fromJson,
  );

  @override
  Future<KbNoteRestoreResult> restoreNote(KbNoteRestoreParams params) =>
      _invoke(
        RpcMethods.kbNoteRestore,
        params: params.toJson(),
        fromJson: KbNoteRestoreResult.fromJson,
      );

  @override
  Future<KbTrashListResult> listTrash(KbTrashListParams params) => _invoke(
    RpcMethods.kbTrashList,
    params: params.toJson(),
    fromJson: KbTrashListResult.fromJson,
  );

  @override
  Future<KbTrashPurgeResult> purgeTrash(KbTrashPurgeParams params) => _invoke(
    RpcMethods.kbTrashPurge,
    params: params.toJson(),
    fromJson: KbTrashPurgeResult.fromJson,
  );

  @override
  Future<KbHistoryListResult> listHistory(KbHistoryListParams params) =>
      _invoke(
        RpcMethods.kbHistoryList,
        params: params.toJson(),
        fromJson: KbHistoryListResult.fromJson,
      );

  @override
  Future<KbHistoryDiffResult> diffHistory(KbHistoryDiffParams params) =>
      _invoke(
        RpcMethods.kbHistoryDiff,
        params: params.toJson(),
        fromJson: KbHistoryDiffResult.fromJson,
      );

  @override
  Future<KbHistoryRestoreResult> restoreHistory(
    KbHistoryRestoreParams params,
  ) => _invoke(
    RpcMethods.kbHistoryRestore,
    params: params.toJson(),
    fromJson: KbHistoryRestoreResult.fromJson,
  );

  @override
  Future<KbSearchResult> search(KbSearchParams params) => _invoke(
    RpcMethods.kbSearch,
    params: params.toJson(),
    fromJson: KbSearchResult.fromJson,
  );

  @override
  Future<KbLinksBacklinksResult> backlinks(KbLinksBacklinksParams params) =>
      _invoke(
        RpcMethods.kbLinksBacklinks,
        params: params.toJson(),
        fromJson: KbLinksBacklinksResult.fromJson,
      );

  @override
  Future<KbLinksOutlinksResult> outlinks(KbLinksOutlinksParams params) =>
      _invoke(
        RpcMethods.kbLinksOutlinks,
        params: params.toJson(),
        fromJson: KbLinksOutlinksResult.fromJson,
      );

  @override
  Future<KbTypeListResult> listTypes(KbTypeListParams params) => _invoke(
    RpcMethods.kbTypeList,
    params: params.toJson(),
    fromJson: KbTypeListResult.fromJson,
  );

  @override
  Future<KbTemplateListResult> listTemplates(KbTemplateListParams params) =>
      _invoke(
        RpcMethods.kbTemplateList,
        params: params.toJson(),
        fromJson: KbTemplateListResult.fromJson,
      );

  @override
  Future<KbTemplateApplyResult> applyTemplate(KbTemplateApplyParams params) =>
      _invoke(
        RpcMethods.kbTemplateApply,
        params: params.toJson(),
        fromJson: KbTemplateApplyResult.fromJson,
      );

  @override
  Future<KbDailyOpenResult> openDaily(KbDailyOpenParams params) => _invoke(
    RpcMethods.kbDailyOpen,
    params: params.toJson(),
    fromJson: KbDailyOpenResult.fromJson,
  );

  @override
  Future<KbBookmarksListResult> listBookmarks(KbBookmarksListParams params) =>
      _invoke(
        RpcMethods.kbBookmarksList,
        params: params.toJson(),
        fromJson: KbBookmarksListResult.fromJson,
      );

  @override
  Future<KbBookmarksSetResult> setBookmarks(KbBookmarksSetParams params) =>
      _invoke(
        RpcMethods.kbBookmarksSet,
        params: params.toJson(),
        fromJson: KbBookmarksSetResult.fromJson,
      );

  @override
  Future<KbAssetUploadChunkResult> uploadAssetChunk(
    KbAssetUploadChunkParams params,
  ) => _invoke(
    RpcMethods.kbAssetUploadChunk,
    params: params.toJson(),
    fromJson: KbAssetUploadChunkResult.fromJson,
  );

  @override
  Future<KbAssetReadChunkResult> readAssetChunk(
    KbAssetReadChunkParams params,
  ) => _invoke(
    RpcMethods.kbAssetReadChunk,
    params: params.toJson(),
    fromJson: KbAssetReadChunkResult.fromJson,
  );
}

/// Strips `rootPath` defensively so Mobile UI and caches can never see or leak
/// host absolute filesystem paths.
KbSummary sanitizeKbSummaryForMobile(KbSummary kb) {
  if (kb.rootPath == null) {
    return kb;
  }
  return KbSummary(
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
  );
}

/// Returns the canonical Obsidian title: the filename stem without `.md`
/// (e.g. `adr/ADR-0001 知识库架构总览.md` -> `ADR-0001 知识库架构总览`).
String kbFilenameStem(String relPath) {
  final file = relPath.split('/').last;
  if (file.toLowerCase().endsWith('.md')) {
    return file.substring(0, file.length - 3);
  }
  return file;
}

/// Returns the parent folder prefix of [relPath] without trailing slash, or
/// empty string when the note sits at the vault root.
String kbParentFolder(String relPath) {
  final slash = relPath.lastIndexOf('/');
  return slash <= 0 ? '' : relPath.substring(0, slash);
}

/// Internal system YAML metadata keys excluded from the user-facing property
/// count so plain notes without real user properties stay completely blank.
const Set<String> kbInternalPropertyKeys = <String>{
  'id',
  'created_at',
  'updated_at',
  'source',
  'title',
};

/// Filters [properties] down to genuine user-defined properties (excluding
/// internal system metadata keys and `type`).
Map<String, Object?> kbUserProperties(Map<String, Object?> properties) {
  return <String, Object?>{
    for (final entry in properties.entries)
      if (!kbInternalPropertyKeys.contains(entry.key) && entry.key != 'type')
        entry.key: entry.value,
  };
}

/// Counts genuine user-defined properties in [properties], matching
/// `pigcode-kb`'s `user_property_count`.
int kbUserPropertyCount(Map<String, Object?> properties) =>
    kbUserProperties(properties).length;

/// Canonical Chinese display label for [KbAgentPolicy].
String kbAgentPolicyLabel(KbAgentPolicy policy) {
  return switch (policy) {
    KbAgentPolicy.readOnly => '只读',
    KbAgentPolicy.approvalWrite => '审批写入',
    KbAgentPolicy.autoWrite => '自动写入',
    KbAgentPolicy.unknown => '未知策略',
  };
}

/// Save lifecycle indicator rendered in the editor status pill.
enum KbSaveStatus { saved, dirty, saving, offlineQueued, conflict, error }

/// Active browser sub-section inside the Mobile KB Workspace.
enum KbBrowserSection { tree, search, bookmarks, tags, trash }

/// Result returned when fetching an asset via chunked RPC or SHA-256 LRU cache.
final class KbLoadedAsset {
  const KbLoadedAsset({
    required this.bytes,
    required this.summary,
    required this.fromCache,
  });

  final Uint8List bytes;
  final KbAssetSummary summary;
  final bool fromCache;
}

/// One open note tab inside the Mobile KB multi-tab Live Preview editor.
final class KbOpenTab {
  const KbOpenTab({
    required this.kbId,
    required this.relPath,
    required this.note,
    required this.workingRawContent,
    required this.workingProperties,
    this.workingNoteType,
    this.isDirty = false,
    this.isOfflineCached = false,
    this.saveStatus = KbSaveStatus.saved,
    this.saveError,
    this.activeConflict,
    this.hasPendingRemoteUpdate = false,
    this.remotePendingRevision,
    this.editorReloadVersion = 0,
    this.lastSavedAt,
  });

  final KbId kbId;
  final String relPath;
  final KbNoteDetail note;
  final String workingRawContent;
  final Map<String, Object?> workingProperties;
  final String? workingNoteType;
  final bool isDirty;
  final bool isOfflineCached;
  final KbSaveStatus saveStatus;
  final String? saveError;
  final KbConflictDetail? activeConflict;
  final bool hasPendingRemoteUpdate;
  final int? remotePendingRevision;
  final int editorReloadVersion;
  final DateTime? lastSavedAt;

  String get key => KbOfflineCache.noteKeyFor(kbId, relPath);

  /// Canonical Obsidian title derived strictly from the filename stem (without `.md`).
  String get title => kbFilenameStem(relPath);

  /// Parent folder path without trailing slash, or empty string at vault root.
  String get folderPath => kbParentFolder(relPath);

  /// Number of genuine user-defined YAML properties (excluding internal system
  /// keys `id`, `created_at`, `updated_at`, `source`, `title`, and `type`).
  int get userPropertyCount => kbUserPropertyCount(workingProperties);

  /// Whether the quiet inline properties disclosure should render below the
  /// Inline Title (`false` -> 0pt blank sheet on plain notes).
  bool get hasVisibleProperties =>
      userPropertyCount > 0 ||
      (workingNoteType != null && workingNoteType!.isNotEmpty) ||
      note.diagnostics.isNotEmpty;

  int get baseRevision => note.summary.revision;

  KbOpenTab copyWith({
    String? relPath,
    KbNoteDetail? note,
    String? workingRawContent,
    Map<String, Object?>? workingProperties,
    String? workingNoteType,
    bool clearWorkingNoteType = false,
    bool? isDirty,
    bool? isOfflineCached,
    KbSaveStatus? saveStatus,
    String? saveError,
    bool clearSaveError = false,
    KbConflictDetail? activeConflict,
    bool clearActiveConflict = false,
    bool? hasPendingRemoteUpdate,
    int? remotePendingRevision,
    bool clearRemotePendingRevision = false,
    int? editorReloadVersion,
    DateTime? lastSavedAt,
  }) {
    return KbOpenTab(
      kbId: kbId,
      relPath: relPath ?? this.relPath,
      note: note ?? this.note,
      workingRawContent: workingRawContent ?? this.workingRawContent,
      workingProperties: workingProperties ?? this.workingProperties,
      workingNoteType: clearWorkingNoteType
          ? null
          : (workingNoteType ?? this.workingNoteType),
      isDirty: isDirty ?? this.isDirty,
      isOfflineCached: isOfflineCached ?? this.isOfflineCached,
      saveStatus: saveStatus ?? this.saveStatus,
      saveError: clearSaveError ? null : (saveError ?? this.saveError),
      activeConflict: clearActiveConflict
          ? null
          : (activeConflict ?? this.activeConflict),
      hasPendingRemoteUpdate:
          hasPendingRemoteUpdate ?? this.hasPendingRemoteUpdate,
      remotePendingRevision: clearRemotePendingRevision
          ? null
          : (remotePendingRevision ?? this.remotePendingRevision),
      editorReloadVersion: editorReloadVersion ?? this.editorReloadVersion,
      lastSavedAt: lastSavedAt ?? this.lastSavedAt,
    );
  }
}

/// Interactive outline heading entry parsed from a Markdown note.
final class KbOutlineHeading {
  const KbOutlineHeading({
    required this.level,
    required this.title,
    required this.lineIndex,
    required this.blockIndex,
  });

  final int level;
  final String title;
  final int lineIndex;
  final int blockIndex;
}

/// Extracts heading outline entries from Markdown (skipping YAML frontmatter
/// and fenced code blocks) with exact line and body-block indices.
List<KbOutlineHeading> extractKbOutline(String rawMarkdown) {
  final lines = rawMarkdown.split('\n');
  var idx = 0;
  if (lines.isNotEmpty && lines.first.trim() == '---') {
    idx = 1;
    while (idx < lines.length && lines[idx].trim() != '---') {
      idx += 1;
    }
    if (idx < lines.length) {
      idx += 1;
    }
  }
  final headings = <KbOutlineHeading>[];
  var inFence = false;
  var fenceChar = '';
  var bodyBlockIndex = 0;
  final headingRe = RegExp(r'^(#{1,6})\s+(.+?)\s*#*\s*$');
  final fenceRe = RegExp(r'^\s*(`{3,}|~{3,})');

  for (var i = idx; i < lines.length; i++) {
    final line = lines[i];
    final fm = fenceRe.firstMatch(line);
    if (fm != null) {
      final token = fm.group(1)!;
      if (!inFence) {
        inFence = true;
        fenceChar = token[0];
      } else if (token[0] == fenceChar) {
        inFence = false;
        bodyBlockIndex += 1;
      }
      continue;
    }
    if (inFence) {
      continue;
    }
    final hm = headingRe.firstMatch(line);
    if (hm != null) {
      headings.add(
        KbOutlineHeading(
          level: hm.group(1)!.length,
          title: hm.group(2)!.trim(),
          lineIndex: i,
          blockIndex: bodyBlockIndex,
        ),
      );
    }
    bodyBlockIndex += 1;
  }
  return headings;
}

/// Reorders a top-level or nested heading section inside [rawMarkdown], moving
/// the heading at [fromHeadingIndex] (together with its body lines until the
/// next heading of equal or higher level) before/after [toHeadingIndex].
String reorderKbOutlineSection(
  String rawMarkdown,
  int fromHeadingIndex,
  int toHeadingIndex,
) {
  final headings = extractKbOutline(rawMarkdown);
  if (fromHeadingIndex < 0 ||
      fromHeadingIndex >= headings.length ||
      toHeadingIndex < 0 ||
      toHeadingIndex >= headings.length ||
      fromHeadingIndex == toHeadingIndex) {
    return rawMarkdown;
  }
  final lines = rawMarkdown.split('\n');
  final fromHeading = headings[fromHeadingIndex];
  final startLine = fromHeading.lineIndex;
  var endLine = lines.length;
  for (var i = fromHeadingIndex + 1; i < headings.length; i++) {
    if (headings[i].level <= fromHeading.level) {
      endLine = headings[i].lineIndex;
      break;
    }
  }

  final targetHeading = headings[toHeadingIndex];
  if (targetHeading.lineIndex >= startLine &&
      targetHeading.lineIndex < endLine) {
    // Cannot move a parent section inside its own descendant.
    return rawMarkdown;
  }

  final section = lines.sublist(startLine, endLine);
  final remaining = <String>[
    ...lines.sublist(0, startLine),
    ...lines.sublist(endLine),
  ];

  int insertAt;
  if (toHeadingIndex < fromHeadingIndex) {
    insertAt = targetHeading.lineIndex;
  } else {
    var targetEnd = lines.length;
    for (var i = toHeadingIndex + 1; i < headings.length; i++) {
      if (headings[i].level <= targetHeading.level) {
        targetEnd = headings[i].lineIndex;
        break;
      }
    }
    insertAt = (targetEnd - section.length).clamp(0, remaining.length);
  }

  remaining.insertAll(insertAt, section);
  return remaining.join('\n');
}

/// Immutable Riverpod state snapshot for the Mobile Knowledge Base workspace.
final class KbState {
  const KbState({
    this.hostId,
    this.isOnline = false,
    this.kbs = const <KbSummary>[],
    this.activeKbId,
    this.isLoadingKbs = false,
    this.isLoadingTree = false,
    this.treeNodes = const <KbTreeNode>[],
    this.totalNotes = 0,
    this.noteTypes = const <KbNoteType>[],
    this.bookmarks = const <KbBookmarkItem>[],
    this.trashItems = const <KbTrashItem>[],
    this.isLoadingTrash = false,
    this.tagCounts = const <String, int>{},
    this.searchQueryText = '',
    this.searchFolderPrefix,
    this.searchTagFilter,
    this.searchTypeFilter,
    this.searchHits = const <KbSearchHit>[],
    this.isSearching = false,
    this.openTabs = const <KbOpenTab>[],
    this.activeTabKey,
    this.backlinks = const <KbBacklinkItem>[],
    this.outlinks = const <KbOutlinkItem>[],
    this.isLoadingLinks = false,
    this.historySnapshots = const <KbSnapshotSummary>[],
    this.isLoadingHistory = false,
    this.activeHistoryDiff,
    this.isLoadingHistoryDiff = false,
    this.pendingDrafts = const <String, KbPendingDraft>{},
    this.conflictCopyNotices = const <KbConflictCopyNotice>[],
    this.cachedNoteCount = 0,
    this.assetCacheBytes = 0,
    this.statusMessage,
    this.errorMessage,
  });

  final HostId? hostId;
  final bool isOnline;
  final List<KbSummary> kbs;
  final KbId? activeKbId;
  final bool isLoadingKbs;
  final bool isLoadingTree;
  final List<KbTreeNode> treeNodes;
  final int totalNotes;
  final List<KbNoteType> noteTypes;
  final List<KbBookmarkItem> bookmarks;
  final List<KbTrashItem> trashItems;
  final bool isLoadingTrash;
  final Map<String, int> tagCounts;
  final String searchQueryText;
  final String? searchFolderPrefix;
  final String? searchTagFilter;
  final String? searchTypeFilter;
  final List<KbSearchHit> searchHits;
  final bool isSearching;
  final List<KbOpenTab> openTabs;
  final String? activeTabKey;
  final List<KbBacklinkItem> backlinks;
  final List<KbOutlinkItem> outlinks;
  final bool isLoadingLinks;
  final List<KbSnapshotSummary> historySnapshots;
  final bool isLoadingHistory;
  final KbHistoryDiffResult? activeHistoryDiff;
  final bool isLoadingHistoryDiff;
  final Map<String, KbPendingDraft> pendingDrafts;
  final List<KbConflictCopyNotice> conflictCopyNotices;
  final int cachedNoteCount;
  final int assetCacheBytes;
  final String? statusMessage;
  final String? errorMessage;

  KbSummary? get activeKb {
    final id = activeKbId;
    if (id == null) {
      return null;
    }
    for (final kb in kbs) {
      if (kb.id == id) {
        return kb;
      }
    }
    return null;
  }

  KbOpenTab? get activeTab {
    final key = activeTabKey;
    if (key == null) {
      return null;
    }
    for (final tab in openTabs) {
      if (tab.key == key) {
        return tab;
      }
    }
    return null;
  }

  KbOpenTab? findTab(KbId kbId, String relPath) {
    final key = KbOfflineCache.noteKeyFor(kbId, relPath);
    for (final tab in openTabs) {
      if (tab.key == key) {
        return tab;
      }
    }
    return null;
  }

  int get pendingDraftCount => pendingDrafts.length;

  bool isBookmarked(String relPath) =>
      bookmarks.any((b) => b.target == relPath);

  /// Flattens every note node from [treeNodes] into `[[` wikilink autocomplete
  /// candidates backed by the live KB tree.
  List<CompletionItem> get wikilinkCatalog {
    final items = <CompletionItem>[];
    void walk(List<KbTreeNode> nodes) {
      for (final node in nodes) {
        if (node.kind == KbTreeNodeKind.note) {
          final stem = node.relPath.replaceAll(RegExp(r'\.md$'), '');
          final display = kbFilenameStem(node.relPath);
          final insert = display == stem
              ? '[[$stem]] '
              : '[[$stem|$display]] ';
          items.add(
            CompletionItem(
              id: stem,
              label: display,
              subtitle: node.relPath,
              insertText: insert,
            ),
          );
        }
        if (node.children.isNotEmpty) {
          walk(node.children);
        }
      }
    }

    walk(treeNodes);
    return items;
  }

  /// All unique folder prefixes present in [treeNodes] for search filter chips.
  List<String> get folderPaths {
    final folders = <String>{};
    void walk(List<KbTreeNode> nodes) {
      for (final node in nodes) {
        if (node.kind == KbTreeNodeKind.folder && node.relPath.isNotEmpty) {
          folders.add(node.relPath);
        }
        if (node.children.isNotEmpty) {
          walk(node.children);
        }
      }
    }

    walk(treeNodes);
    final sorted = folders.toList()..sort();
    return sorted;
  }

  KbState copyWith({
    HostId? hostId,
    bool clearHostId = false,
    bool? isOnline,
    List<KbSummary>? kbs,
    KbId? activeKbId,
    bool clearActiveKbId = false,
    bool? isLoadingKbs,
    bool? isLoadingTree,
    List<KbTreeNode>? treeNodes,
    int? totalNotes,
    List<KbNoteType>? noteTypes,
    List<KbBookmarkItem>? bookmarks,
    List<KbTrashItem>? trashItems,
    bool? isLoadingTrash,
    Map<String, int>? tagCounts,
    String? searchQueryText,
    String? searchFolderPrefix,
    bool clearSearchFolderPrefix = false,
    String? searchTagFilter,
    bool clearSearchTagFilter = false,
    String? searchTypeFilter,
    bool clearSearchTypeFilter = false,
    List<KbSearchHit>? searchHits,
    bool? isSearching,
    List<KbOpenTab>? openTabs,
    String? activeTabKey,
    bool clearActiveTabKey = false,
    List<KbBacklinkItem>? backlinks,
    List<KbOutlinkItem>? outlinks,
    bool? isLoadingLinks,
    List<KbSnapshotSummary>? historySnapshots,
    bool? isLoadingHistory,
    KbHistoryDiffResult? activeHistoryDiff,
    bool clearActiveHistoryDiff = false,
    bool? isLoadingHistoryDiff,
    Map<String, KbPendingDraft>? pendingDrafts,
    List<KbConflictCopyNotice>? conflictCopyNotices,
    int? cachedNoteCount,
    int? assetCacheBytes,
    String? statusMessage,
    bool clearStatusMessage = false,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return KbState(
      hostId: clearHostId ? null : (hostId ?? this.hostId),
      isOnline: isOnline ?? this.isOnline,
      kbs: kbs ?? this.kbs,
      activeKbId: clearActiveKbId ? null : (activeKbId ?? this.activeKbId),
      isLoadingKbs: isLoadingKbs ?? this.isLoadingKbs,
      isLoadingTree: isLoadingTree ?? this.isLoadingTree,
      treeNodes: treeNodes ?? this.treeNodes,
      totalNotes: totalNotes ?? this.totalNotes,
      noteTypes: noteTypes ?? this.noteTypes,
      bookmarks: bookmarks ?? this.bookmarks,
      trashItems: trashItems ?? this.trashItems,
      isLoadingTrash: isLoadingTrash ?? this.isLoadingTrash,
      tagCounts: tagCounts ?? this.tagCounts,
      searchQueryText: searchQueryText ?? this.searchQueryText,
      searchFolderPrefix: clearSearchFolderPrefix
          ? null
          : (searchFolderPrefix ?? this.searchFolderPrefix),
      searchTagFilter: clearSearchTagFilter
          ? null
          : (searchTagFilter ?? this.searchTagFilter),
      searchTypeFilter: clearSearchTypeFilter
          ? null
          : (searchTypeFilter ?? this.searchTypeFilter),
      searchHits: searchHits ?? this.searchHits,
      isSearching: isSearching ?? this.isSearching,
      openTabs: openTabs ?? this.openTabs,
      activeTabKey: clearActiveTabKey
          ? null
          : (activeTabKey ?? this.activeTabKey),
      backlinks: backlinks ?? this.backlinks,
      outlinks: outlinks ?? this.outlinks,
      isLoadingLinks: isLoadingLinks ?? this.isLoadingLinks,
      historySnapshots: historySnapshots ?? this.historySnapshots,
      isLoadingHistory: isLoadingHistory ?? this.isLoadingHistory,
      activeHistoryDiff: clearActiveHistoryDiff
          ? null
          : (activeHistoryDiff ?? this.activeHistoryDiff),
      isLoadingHistoryDiff: isLoadingHistoryDiff ?? this.isLoadingHistoryDiff,
      pendingDrafts: pendingDrafts ?? this.pendingDrafts,
      conflictCopyNotices: conflictCopyNotices ?? this.conflictCopyNotices,
      cachedNoteCount: cachedNoteCount ?? this.cachedNoteCount,
      assetCacheBytes: assetCacheBytes ?? this.assetCacheBytes,
      statusMessage: clearStatusMessage
          ? null
          : (statusMessage ?? this.statusMessage),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Injectable local persistence store for KB offline read cache & asset LRU.
final Provider<KbLocalStore> kbLocalStoreProvider = Provider<KbLocalStore>(
  (ref) => FileSystemKbLocalStore(),
);

/// Configurable asset LRU byte cap (200 MiB default; override smaller in tests).
final Provider<int> kbAssetCacheMaxBytesProvider = Provider<int>(
  (ref) => kDefaultKbAssetCacheMaxBytes,
);

/// Configurable debounced autosave duration (500ms default per RFC §5.3).
final Provider<Duration> kbAutosaveDebounceProvider = Provider<Duration>(
  (ref) => const Duration(milliseconds: 500),
);

/// Optional direct [KbRpcClient] override for unit/widget tests or custom E2E harnesses.
///
/// When `null` (production default), [KbNotifier] wraps the live
/// [ConnectionNotifier.rpcClient] automatically.
final Provider<KbRpcClient?> kbRpcClientOverrideProvider =
    Provider<KbRpcClient?>((ref) => null);

/// Shared SHA-256 chunked asset LRU cache instance.
final Provider<KbAssetLruCache> kbAssetCacheProvider =
    Provider<KbAssetLruCache>((ref) {
      return KbAssetLruCache(
        store: ref.watch(kbLocalStoreProvider),
        maxBytes: ref.watch(kbAssetCacheMaxBytesProvider),
        clock: ref.watch(clockProvider),
      );
    });

/// Shared lightweight offline recent-note cache + pending draft queue instance.
final Provider<KbOfflineCache> kbOfflineCacheProvider =
    Provider<KbOfflineCache>((ref) {
      return KbOfflineCache(
        store: ref.watch(kbLocalStoreProvider),
        clock: ref.watch(clockProvider),
      );
    });

/// Riverpod notifier orchestrating Mobile Knowledge Base live `kb.*` RPCs,
/// real-time notifications, 500ms autosave + conflict handling, offline read
/// cache + pending draft conflict-copy queue, and 32 KiB chunked asset cache.
final class KbNotifier extends Notifier<KbState> {
  PigcodeKbRpcClient? _ownedRpcWrapper;
  KbRpcClient? _activeClient;
  StreamSubscription<KbNotificationEvent>? _notifSub;
  int _boundSessionId = 0;
  int _attachGeneration = 0;
  KbId? _subscribedKbId;
  bool _disposed = false;
  bool _flushingDrafts = false;
  final Map<String, Timer> _autosaveTimers = <String, Timer>{};
  final Set<String> _inFlightOwnWrites = <String>{};
  final Map<String, int> _lastOwnWrittenRevision = <String, int>{};

  void _recordOwnWrittenRevision(String tabKey, int revision) {
    final prev = _lastOwnWrittenRevision[tabKey];
    if (prev == null || revision > prev) {
      _lastOwnWrittenRevision[tabKey] = revision;
    }
  }

  KbAssetLruCache get assetCache => ref.read(kbAssetCacheProvider);
  KbOfflineCache get offlineCache => ref.read(kbOfflineCacheProvider);

  @override
  KbState build() {
    _disposed = false;

    final overrideClient = ref.watch(kbRpcClientOverrideProvider);

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (ref.read(kbRpcClientOverrideProvider) != null) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        _cancelAllAutosaveTimers();
        unawaited(_detachClient());
        state = KbState(
          hostId: next.activeHostId,
          isOnline: next.isReady,
          pendingDrafts: offlineCache.pendingDrafts,
          cachedNoteCount: offlineCache.cachedNoteCount,
          assetCacheBytes: assetCache.totalBytes,
        );
        unawaited(_hydrateOfflineForHost(next.activeHostId));
      }
      if (next.isReady && next.rpcSessionId != _boundSessionId) {
        unawaited(_attachFromConnection(next));
      } else if (!next.isReady && _boundSessionId != 0) {
        unawaited(_detachClient());
        if (!_disposed) {
          state = state.copyWith(isOnline: false);
        }
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _cancelAllAutosaveTimers();
      unawaited(_detachClient());
    });

    if (overrideClient != null) {
      Future<void>.microtask(() {
        if (!_disposed) {
          unawaited(_attachInjectedClient(overrideClient));
        }
      });
      return const KbState(isOnline: true);
    }

    final currentConn = ref.read(connectionProvider);
    Future<void>.microtask(() async {
      if (_disposed) {
        return;
      }
      await _hydrateCaches();
      if (_disposed) {
        return;
      }
      final latestConn = ref.read(connectionProvider);
      if (latestConn.isReady) {
        await _attachFromConnection(latestConn);
      } else {
        await _hydrateOfflineForHost(latestConn.activeHostId);
      }
    });

    return KbState(
      hostId: currentConn.activeHostId,
      isOnline: currentConn.isReady,
    );
  }

  Future<void> _hydrateCaches() async {
    await offlineCache.hydrate();
    await assetCache.hydrate();
    if (!_disposed) {
      state = state.copyWith(
        pendingDrafts: offlineCache.pendingDrafts,
        cachedNoteCount: offlineCache.cachedNoteCount,
        assetCacheBytes: assetCache.totalBytes,
      );
    }
  }

  Future<void> _hydrateOfflineForHost(HostId? hostId) async {
    await _hydrateCaches();
    if (_disposed || hostId == null) {
      return;
    }
    final cachedKbs = offlineCache.readCachedKbsForHost(hostId);
    if (cachedKbs.isEmpty) {
      return;
    }
    final nextKbId =
        state.activeKbId != null &&
            cachedKbs.any((k) => k.id == state.activeKbId)
        ? state.activeKbId
        : cachedKbs.first.id;
    final cachedTree = nextKbId != null
        ? offlineCache.readCachedTreeForKb(nextKbId)
        : const <KbTreeNode>[];
    state = state.copyWith(
      hostId: hostId,
      kbs: cachedKbs,
      activeKbId: nextKbId,
      treeNodes: cachedTree,
      totalNotes: _countTreeNotes(cachedTree),
      pendingDrafts: offlineCache.pendingDrafts,
      cachedNoteCount: offlineCache.cachedNoteCount,
      assetCacheBytes: assetCache.totalBytes,
    );
  }

  Future<void> _attachInjectedClient(KbRpcClient client) async {
    await _hydrateCaches();
    if (_disposed) {
      return;
    }
    await _detachClient();
    _activeClient = client;
    _notifSub = client.notifications.listen(_handleNotification);
    if (!_disposed) {
      state = state.copyWith(
        isOnline: true,
        pendingDrafts: offlineCache.pendingDrafts,
        cachedNoteCount: offlineCache.cachedNoteCount,
        assetCacheBytes: assetCache.totalBytes,
      );
    }
    await _onConnected();
  }

  Future<void> _attachFromConnection(HostConnectionState connection) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null || !connection.isReady) {
      return;
    }
    final sessionId = connection.rpcSessionId;
    if (_boundSessionId == sessionId && _activeClient != null) {
      return;
    }
    // Claim sessionId synchronously before any await to prevent concurrent
    // re-entry when connectionProvider emits hostStatus updates.
    _boundSessionId = sessionId;
    final gen = ++_attachGeneration;

    await _hydrateCaches();
    if (_disposed || gen != _attachGeneration) {
      return;
    }
    await _detachClient(resetSessionId: false);
    if (_disposed || gen != _attachGeneration) {
      return;
    }
    final wrapper = PigcodeKbRpcClient(rpc);
    _ownedRpcWrapper = wrapper;
    _activeClient = wrapper;
    _notifSub = wrapper.notifications.listen(_handleNotification);
    if (!_disposed) {
      state = state.copyWith(
        hostId: connection.activeHostId,
        isOnline: true,
        clearErrorMessage: true,
      );
    }
    await _onConnected();
  }

  Future<void> _detachClient({bool resetSessionId = true}) async {
    final prevKb = _subscribedKbId;
    final prevClient = _activeClient;
    _subscribedKbId = null;
    if (resetSessionId) {
      _boundSessionId = 0;
    }
    _activeClient = null;
    _inFlightOwnWrites.clear();
    _lastOwnWrittenRevision.clear();
    final sub = _notifSub;
    _notifSub = null;
    if (sub != null) {
      await sub.cancel();
    }
    if (prevKb != null && prevClient != null) {
      try {
        await prevClient.unsubscribe(KbUnsubscribeParams(kbId: prevKb));
      } catch (_) {}
    }
    final wrapper = _ownedRpcWrapper;
    _ownedRpcWrapper = null;
    if (wrapper != null) {
      await wrapper.dispose();
    }
  }

  Future<void> _onConnected() async {
    await refreshKbs();
    if (_disposed) {
      return;
    }
    await flushPendingDrafts();
  }

  /// Refreshes the Host's registered Knowledge Bases (`kb.list`), automatically
  /// subscribing to and loading the active KB.
  Future<void> refreshKbs() async {
    await _hydrateCaches();
    final client = _activeClient;
    final hostId = state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (client == null) {
      await _hydrateOfflineForHost(hostId);
      return;
    }
    if (!_disposed) {
      state = state.copyWith(isLoadingKbs: true, clearErrorMessage: true);
    }
    try {
      final res = await client.listKbs();
      if (_disposed) {
        return;
      }
      final sanitized = res.kbs
          .map(sanitizeKbSummaryForMobile)
          .toList(growable: false);
      if (hostId != null) {
        await offlineCache.cacheKbsForHost(hostId, sanitized);
      }
      KbId? nextActive = state.activeKbId;
      if (nextActive == null || !sanitized.any((k) => k.id == nextActive)) {
        nextActive = sanitized.isNotEmpty ? sanitized.first.id : null;
      }
      state = state.copyWith(
        kbs: List<KbSummary>.unmodifiable(sanitized),
        activeKbId: nextActive,
        clearActiveKbId: nextActive == null,
        isLoadingKbs: false,
        clearErrorMessage: true,
      );
      if (nextActive != null) {
        await selectKb(nextActive, forceReload: true);
      }
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(
          isLoadingKbs: false,
          errorMessage: describeError(err),
        );
      }
    }
  }

  /// Switches the active Knowledge Base, manages `kb.subscribe`/`kb.unsubscribe`,
  /// and loads tree, types, bookmarks, trash, and tag index.
  Future<void> selectKb(KbId kbId, {bool forceReload = false}) async {
    if (!forceReload &&
        state.activeKbId == kbId &&
        _subscribedKbId == kbId &&
        state.treeNodes.isNotEmpty) {
      return;
    }
    final client = _activeClient;
    final previousSub = _subscribedKbId;

    if (!_disposed) {
      state = state.copyWith(
        activeKbId: kbId,
        isLoadingTree: true,
        clearErrorMessage: true,
      );
    }

    if (client == null) {
      final cachedTree = offlineCache.readCachedTreeForKb(kbId);
      if (!_disposed) {
        state = state.copyWith(
          treeNodes: cachedTree,
          totalNotes: _countTreeNotes(cachedTree),
          isLoadingTree: false,
        );
      }
      return;
    }

    if (previousSub != null && previousSub != kbId) {
      try {
        await client.unsubscribe(KbUnsubscribeParams(kbId: previousSub));
      } catch (_) {}
      _subscribedKbId = null;
    }
    if (_subscribedKbId != kbId) {
      try {
        await client.subscribe(KbSubscribeParams(kbId: kbId));
        _subscribedKbId = kbId;
      } catch (_) {}
    }

    await Future.wait<void>(<Future<void>>[
      refreshTree(kbId: kbId),
      _loadTypesBestEffort(kbId),
      loadBookmarks(kbId: kbId),
      loadTrash(kbId: kbId),
      _refreshTagsBestEffort(kbId),
    ]);
  }

  /// Refreshes the POSIX relative-path file tree via `kb.tree`.
  Future<void> refreshTree({KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    if (targetKbId == null) {
      return;
    }
    final client = _activeClient;
    if (client == null) {
      final cached = offlineCache.readCachedTreeForKb(targetKbId);
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          treeNodes: cached,
          totalNotes: _countTreeNotes(cached),
          isLoadingTree: false,
        );
      }
      return;
    }
    if (!_disposed && state.activeKbId == targetKbId) {
      state = state.copyWith(isLoadingTree: true);
    }
    try {
      final res = await client.tree(
        KbTreeParams(kbId: targetKbId, includeAssets: true),
      );
      await offlineCache.cacheTreeForKb(targetKbId, res.root);
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          treeNodes: List<KbTreeNode>.unmodifiable(res.root),
          totalNotes: res.totalNotes,
          isLoadingTree: false,
          clearErrorMessage: true,
        );
      }
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          isLoadingTree: false,
          errorMessage: describeError(err),
        );
      }
    }
  }

  Future<void> _loadTypesBestEffort(KbId kbId) async {
    final client = _activeClient;
    if (client == null) {
      return;
    }
    try {
      final res = await client.listTypes(KbTypeListParams(kbId: kbId));
      if (!_disposed && state.activeKbId == kbId) {
        state = state.copyWith(
          noteTypes: List<KbNoteType>.unmodifiable(res.types),
        );
      }
    } catch (_) {}
  }

  Future<void> _refreshTagsBestEffort(KbId kbId) async {
    final client = _activeClient;
    if (client == null) {
      return;
    }
    try {
      final res = await client.search(
        KbSearchParams(kbId: kbId, query: const KbSearchQuery(limit: 200)),
      );
      final counts = <String, int>{};
      for (final hit in res.hits) {
        for (final tag in hit.note.tags) {
          counts[tag] = (counts[tag] ?? 0) + 1;
        }
      }
      if (!_disposed && state.activeKbId == kbId) {
        state = state.copyWith(tagCounts: Map<String, int>.unmodifiable(counts));
      }
    } catch (_) {}
  }

  /// Opens a note by `(kbId, relPath)` into a multi-tab editor tab.
  ///
  /// Uses live `kb.note.read` when connected (caching the result in
  /// [KbOfflineCache]), or falls back seamlessly to the offline read cache +
  /// any pending offline draft when disconnected.
  Future<KbOpenTab?> openNote(
    String relPath, {
    KbId? kbId,
    bool activate = true,
  }) async {
    await _hydrateCaches();
    final targetKbId = kbId ?? state.activeKbId;
    if (targetKbId == null) {
      return null;
    }

    final existing = state.findTab(targetKbId, relPath);
    if (existing != null && existing.isDirty) {
      if (activate && !_disposed) {
        state = state.copyWith(activeTabKey: existing.key);
        unawaited(loadInspectorForActiveTab());
      }
      return existing;
    }

    final client = _activeClient;
    KbNoteDetail? detail;
    var fromOfflineCache = false;

    if (client != null) {
      try {
        final res = await client.readNote(
          KbNoteReadParams(kbId: targetKbId, relPath: relPath),
        );
        detail = res.note;
        await offlineCache.cacheNote(targetKbId, detail);
      } catch (err) {
        await _handleRpcFailure(err);
        // Fall back to offline cache on disconnect / transient network failure.
        final cached = offlineCache.readCachedNote(targetKbId, relPath);
        if (cached != null && _isOfflineTransportError(err)) {
          detail = cached.detail;
          fromOfflineCache = true;
        } else {
          if (!_disposed) {
            state = state.copyWith(errorMessage: describeError(err));
          }
          return null;
        }
      }
    } else {
      final cached = offlineCache.readCachedNote(targetKbId, relPath);
      if (cached == null) {
        if (!_disposed) {
          state = state.copyWith(errorMessage: '离线状态下仅可打开最近缓存过的笔记。');
        }
        return null;
      }
      detail = cached.detail;
      fromOfflineCache = true;
    }

    if (_disposed) {
      return null;
    }

    final pending = offlineCache.getDraft(targetKbId, relPath);
    final baseProps = _extractPropertiesMap(detail.properties);
    final workingRaw = pending?.rawContent ?? detail.rawContent;
    final workingProps = pending?.properties ?? baseProps;
    final workingType = pending?.noteType ?? detail.summary.noteType;

    final nextTab = KbOpenTab(
      kbId: targetKbId,
      relPath: detail.summary.relPath,
      note: detail,
      workingRawContent: workingRaw,
      workingProperties: Map<String, Object?>.unmodifiable(workingProps),
      workingNoteType: workingType,
      isDirty: pending != null,
      isOfflineCached: fromOfflineCache,
      saveStatus: pending != null
          ? KbSaveStatus.offlineQueued
          : KbSaveStatus.saved,
      editorReloadVersion: (existing?.editorReloadVersion ?? 0) + 1,
    );

    _upsertTab(nextTab, activate: activate);
    if (!_disposed) {
      state = state.copyWith(
        cachedNoteCount: offlineCache.cachedNoteCount,
        pendingDrafts: offlineCache.pendingDrafts,
        clearErrorMessage: true,
      );
    }
    if (activate && client != null) {
      unawaited(loadInspectorForActiveTab());
    }
    return nextTab;
  }

  /// Resolves a wikilink target (e.g. `adr/0002`, `架构决策#存储层`, `笔记`) and opens it.
  Future<KbOpenTab?> openWikilinkTarget(String rawTarget) async {
    final kbId = state.activeKbId;
    if (kbId == null) {
      return null;
    }
    var target = rawTarget.trim();
    final hashIdx = target.indexOf('#');
    if (hashIdx >= 0) {
      target = target.substring(0, hashIdx).trim();
    }
    if (target.isEmpty) {
      return state.activeTab;
    }
    final normalized = target.endsWith('.md') ? target : '$target.md';
    final matchedPath = _resolveRelPathFromTree(target, normalized);
    if (matchedPath != null) {
      return openNote(matchedPath, kbId: kbId);
    }
    return openNote(normalized, kbId: kbId);
  }

  String? _resolveRelPathFromTree(String stem, String withMd) {
    final lowerStem = stem.toLowerCase();
    final lowerWithMd = withMd.toLowerCase();
    String? exactMatch;
    String? basenameMatch;
    String? titleMatch;

    void walk(List<KbTreeNode> nodes) {
      for (final node in nodes) {
        if (node.kind == KbTreeNodeKind.note) {
          final relLower = node.relPath.toLowerCase();
          final relStem = relLower.replaceAll(RegExp(r'\.md$'), '');
          final base = relStem.split('/').last;
          if (relLower == lowerWithMd || relStem == lowerStem) {
            exactMatch ??= node.relPath;
          } else if (base == lowerStem) {
            basenameMatch ??= node.relPath;
          } else if ((node.title ?? '').toLowerCase() == lowerStem) {
            titleMatch ??= node.relPath;
          }
        }
        if (node.children.isNotEmpty) {
          walk(node.children);
        }
      }
    }

    walk(state.treeNodes);
    return exactMatch ?? basenameMatch ?? titleMatch;
  }

  /// Switches the focused tab without reloading clean state.
  void activateTab(String tabKey) {
    if (!state.openTabs.any((t) => t.key == tabKey)) {
      return;
    }
    if (state.activeTabKey != tabKey) {
      state = state.copyWith(
        activeTabKey: tabKey,
        backlinks: const <KbBacklinkItem>[],
        outlinks: const <KbOutlinkItem>[],
        historySnapshots: const <KbSnapshotSummary>[],
        clearActiveHistoryDiff: true,
      );
      if (_activeClient != null) {
        unawaited(loadInspectorForActiveTab());
      }
    }
  }

  /// Closes an open editor tab cleanly.
  void closeTab(String tabKey) {
    _autosaveTimers.remove(tabKey)?.cancel();
    _lastOwnWrittenRevision.remove(tabKey);
    _inFlightOwnWrites.remove(tabKey);
    final remaining = state.openTabs
        .where((t) => t.key != tabKey)
        .toList(growable: false);
    String? nextActive = state.activeTabKey;
    if (nextActive == tabKey) {
      nextActive = remaining.isNotEmpty ? remaining.last.key : null;
    }
    state = state.copyWith(
      openTabs: List<KbOpenTab>.unmodifiable(remaining),
      activeTabKey: nextActive,
      clearActiveTabKey: nextActive == null,
      backlinks: const <KbBacklinkItem>[],
      outlinks: const <KbOutlinkItem>[],
      historySnapshots: const <KbSnapshotSummary>[],
      clearActiveHistoryDiff: true,
    );
    if (nextActive != null && _activeClient != null) {
      unawaited(loadInspectorForActiveTab());
    }
  }

  /// Records an in-editor Markdown edit and schedules the 500ms debounced
  /// autosave (or queues into the offline pending draft queue if disconnected).
  void editTabContent(String tabKey, String nextRawContent) {
    final tab = _tabByKey(tabKey);
    if (tab == null || tab.workingRawContent == nextRawContent) {
      return;
    }
    final isOffline = _activeClient == null;
    final updated = tab.copyWith(
      workingRawContent: nextRawContent,
      isDirty: true,
      saveStatus: isOffline ? KbSaveStatus.offlineQueued : KbSaveStatus.dirty,
      clearSaveError: true,
    );
    _upsertTab(updated, activate: false);

    _autosaveTimers.remove(tabKey)?.cancel();
    if (isOffline) {
      unawaited(_enqueueTabAsOfflineDraft(updated));
      return;
    }
    _scheduleAutosave(tabKey);
  }

  void _scheduleAutosave(String tabKey) {
    _autosaveTimers.remove(tabKey)?.cancel();
    final debounce = ref.read(kbAutosaveDebounceProvider);
    _autosaveTimers[tabKey] = Timer(debounce, () {
      _autosaveTimers.remove(tabKey);
      if (!_disposed) {
        unawaited(saveTabNow(tabKey));
      }
    });
  }

  /// Updates structured YAML Frontmatter properties (and optional `noteType`)
  /// and saves immediately with optimistic concurrency (`baseRevision`).
  Future<bool> updateTabProperties(
    String tabKey, {
    required Map<String, Object?> propertiesPatch,
    String? noteType,
  }) async {
    final tab = _tabByKey(tabKey);
    if (tab == null) {
      return false;
    }
    final merged = Map<String, Object?>.of(tab.workingProperties);
    final outgoingPatch = Map<String, Object?>.of(propertiesPatch);
    for (final entry in propertiesPatch.entries) {
      if (entry.value == null) {
        merged.remove(entry.key);
      } else {
        merged[entry.key] = entry.value;
      }
    }
    if (noteType != null) {
      if (noteType.isEmpty) {
        merged.remove('type');
        // Real pigcode-host clears YAML keys only when explicitly mapped to
        // `null` in `properties` (remove_null_properties: true).
        outgoingPatch['type'] = null;
      } else {
        merged['type'] = noteType;
      }
    }

    final updated = tab.copyWith(
      workingProperties: Map<String, Object?>.unmodifiable(merged),
      workingNoteType: noteType != null && noteType.isEmpty ? null : noteType,
      clearWorkingNoteType: noteType != null && noteType.isEmpty,
      isDirty: true,
      saveStatus: _activeClient == null
          ? KbSaveStatus.offlineQueued
          : KbSaveStatus.saving,
      clearSaveError: true,
    );
    _upsertTab(updated, activate: false);

    return _saveTabInternal(
      tabKey,
      propertiesPatch: outgoingPatch,
      noteTypePatch: noteType != null && noteType.isNotEmpty ? noteType : null,
      snapshotReason: KbSnapshotReason.manual,
    );
  }

  /// Immediately persists the tab carrying `baseRevision` (no debounce delay).
  Future<bool> saveTabNow(
    String tabKey, {
    KbSnapshotReason snapshotReason = KbSnapshotReason.manual,
  }) {
    _autosaveTimers.remove(tabKey)?.cancel();
    return _saveTabInternal(tabKey, snapshotReason: snapshotReason);
  }

  Future<bool> _saveTabInternal(
    String tabKey, {
    Map<String, Object?>? propertiesPatch,
    String? noteTypePatch,
    KbSnapshotReason? snapshotReason,
  }) async {
    final tab = _tabByKey(tabKey);
    if (tab == null) {
      return false;
    }
    if (!tab.isDirty && propertiesPatch == null && noteTypePatch == null) {
      return true;
    }
    final client = _activeClient;
    if (client == null) {
      await _enqueueTabAsOfflineDraft(
        tab,
        propertiesPatch: propertiesPatch,
        noteTypePatch: noteTypePatch,
      );
      return false;
    }

    _upsertTab(
      tab.copyWith(saveStatus: KbSaveStatus.saving, clearSaveError: true),
      activate: false,
    );

    _inFlightOwnWrites.add(tabKey);
    try {
      final res = await client.updateNote(
        KbNoteUpdateParams(
          kbId: tab.kbId,
          relPath: tab.relPath,
          baseRevision: tab.baseRevision,
          rawContent: tab.workingRawContent,
          properties: propertiesPatch,
          noteType: noteTypePatch,
          snapshotReason: snapshotReason,
        ),
      );
      _recordOwnWrittenRevision(tabKey, res.note.summary.revision);
      if (_disposed) {
        return true;
      }
      await offlineCache.cacheNote(tab.kbId, res.note);
      await offlineCache.removeDraft(tab.kbId, tab.relPath);

      final latestTab = _tabByKey(tabKey);
      if (latestTab != null) {
        final stillHasNewerLocalEdits =
            latestTab.workingRawContent != tab.workingRawContent;
        final syncedTab = latestTab.copyWith(
          note: res.note,
          workingRawContent: stillHasNewerLocalEdits
              ? latestTab.workingRawContent
              : res.note.rawContent,
          workingProperties: Map<String, Object?>.unmodifiable(
            _extractPropertiesMap(res.note.properties),
          ),
          workingNoteType: res.note.summary.noteType,
          clearWorkingNoteType: res.note.summary.noteType == null,
          isDirty: stillHasNewerLocalEdits,
          isOfflineCached: false,
          saveStatus: stillHasNewerLocalEdits
              ? KbSaveStatus.dirty
              : KbSaveStatus.saved,
          clearActiveConflict: true,
          hasPendingRemoteUpdate: false,
          clearRemotePendingRevision: true,
          clearSaveError: true,
          editorReloadVersion:
              (propertiesPatch != null || noteTypePatch != null) &&
                  !stillHasNewerLocalEdits
              ? latestTab.editorReloadVersion + 1
              : latestTab.editorReloadVersion,
          lastSavedAt: ref.read(clockProvider)(),
        );
        _upsertTab(syncedTab, activate: false);
      }
      state = state.copyWith(
        pendingDrafts: offlineCache.pendingDrafts,
        cachedNoteCount: offlineCache.cachedNoteCount,
      );
      return true;
    } on RpcRemoteException catch (err) {
      await _handleRpcFailure(err);
      if (_disposed) {
        return false;
      }
      if (err.code == ErrorCode.conflict) {
        final detail = await _extractConflictDetail(
          err: err,
          kbId: tab.kbId,
          relPath: tab.relPath,
          expectedRevision: tab.baseRevision,
        );
        final latestTab = _tabByKey(tabKey);
        if (latestTab != null) {
          _upsertTab(
            latestTab.copyWith(
              saveStatus: KbSaveStatus.conflict,
              activeConflict: detail,
              saveError: '检测到远端版本冲突（本地基于 r${tab.baseRevision}，远端已是 r${detail?.currentRevision ?? '?'}）',
            ),
            activate: false,
          );
        }
        return false;
      }
      final latestTab = _tabByKey(tabKey);
      if (latestTab != null) {
        _upsertTab(
          latestTab.copyWith(
            saveStatus: KbSaveStatus.error,
            saveError: describeError(err),
          ),
          activate: false,
        );
      }
      return false;
    } catch (err) {
      if (_disposed) {
        return false;
      }
      if (_isOfflineTransportError(err)) {
        final latestTab = _tabByKey(tabKey) ?? tab;
        await _enqueueTabAsOfflineDraft(
          latestTab,
          propertiesPatch: propertiesPatch,
          noteTypePatch: noteTypePatch,
        );
        return false;
      }
      final latestTab = _tabByKey(tabKey);
      if (latestTab != null) {
        _upsertTab(
          latestTab.copyWith(
            saveStatus: KbSaveStatus.error,
            saveError: describeError(err),
          ),
          activate: false,
        );
      }
      return false;
    } finally {
      _inFlightOwnWrites.remove(tabKey);
    }
  }

  Future<void> _enqueueTabAsOfflineDraft(
    KbOpenTab tab, {
    Map<String, Object?>? propertiesPatch,
    String? noteTypePatch,
  }) async {
    final draft = KbPendingDraft(
      kbId: tab.kbId,
      relPath: tab.relPath,
      baseRevision: tab.baseRevision,
      baseSha256: tab.note.contentSha256,
      rawContent: tab.workingRawContent,
      properties: propertiesPatch,
      noteType: noteTypePatch,
      queuedAtIso: ref.read(clockProvider)().toUtc().toIso8601String(),
    );
    await offlineCache.enqueueDraft(draft);
    if (!_disposed) {
      _upsertTab(
        tab.copyWith(
          saveStatus: KbSaveStatus.offlineQueued,
          isDirty: true,
          clearSaveError: true,
        ),
        activate: false,
      );
      state = state.copyWith(pendingDrafts: offlineCache.pendingDrafts);
    }
  }

  /// Resolves an active conflict by keeping local edits against remote revision.
  Future<bool> resolveConflictKeepLocal(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final conflict = tab?.activeConflict;
    final client = _activeClient;
    if (tab == null || conflict == null || client == null) {
      return false;
    }
    _upsertTab(
      tab.copyWith(saveStatus: KbSaveStatus.saving, clearSaveError: true),
      activate: false,
    );
    try {
      final res = await client.updateNote(
        KbNoteUpdateParams(
          kbId: tab.kbId,
          relPath: tab.relPath,
          baseRevision: conflict.currentRevision,
          rawContent: tab.workingRawContent,
          snapshotReason: KbSnapshotReason.manual,
        ),
      );
      await offlineCache.cacheNote(tab.kbId, res.note);
      await offlineCache.removeDraft(tab.kbId, tab.relPath);
      if (!_disposed) {
        _upsertTab(
          tab.copyWith(
            note: res.note,
            workingRawContent: res.note.rawContent,
            workingProperties: Map<String, Object?>.unmodifiable(
              _extractPropertiesMap(res.note.properties),
            ),
            workingNoteType: res.note.summary.noteType,
            clearWorkingNoteType: res.note.summary.noteType == null,
            isDirty: false,
            saveStatus: KbSaveStatus.saved,
            clearActiveConflict: true,
            hasPendingRemoteUpdate: false,
            clearRemotePendingRevision: true,
            clearSaveError: true,
            lastSavedAt: ref.read(clockProvider)(),
          ),
          activate: false,
        );
        state = state.copyWith(
          pendingDrafts: offlineCache.pendingDrafts,
          statusMessage: '已保留本地版本并覆盖远端（r${res.note.summary.revision}）。',
        );
      }
      return true;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        _upsertTab(
          tab.copyWith(
            saveStatus: KbSaveStatus.conflict,
            saveError: describeError(err),
          ),
          activate: false,
        );
      }
      return false;
    }
  }

  /// Resolves an active conflict by adopting the latest remote revision.
  Future<void> resolveConflictUseRemote(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final conflict = tab?.activeConflict;
    if (tab == null || conflict == null) {
      return;
    }
    final remote = conflict.remoteNote;
    await offlineCache.cacheNote(tab.kbId, remote);
    await offlineCache.removeDraft(tab.kbId, tab.relPath);
    if (!_disposed) {
      _upsertTab(
        tab.copyWith(
          note: remote,
          workingRawContent: remote.rawContent,
          workingProperties: Map<String, Object?>.unmodifiable(
            _extractPropertiesMap(remote.properties),
          ),
          workingNoteType: remote.summary.noteType,
          clearWorkingNoteType: remote.summary.noteType == null,
          isDirty: false,
          saveStatus: KbSaveStatus.saved,
          clearActiveConflict: true,
          hasPendingRemoteUpdate: false,
          clearRemotePendingRevision: true,
          clearSaveError: true,
          editorReloadVersion: tab.editorReloadVersion + 1,
        ),
        activate: false,
      );
      state = state.copyWith(
        pendingDrafts: offlineCache.pendingDrafts,
        statusMessage: '已采用远端最新版本（r${remote.summary.revision}）。',
      );
    }
  }

  /// Resolves an active conflict by saving local edits to a conflict-copy note
  /// (`原名 (冲突 YYYY-MM-DD HH-mm).md`) and adopting remote in the original note.
  Future<KbOpenTab?> resolveConflictSaveAsCopy(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final conflict = tab?.activeConflict;
    final client = _activeClient;
    if (tab == null || conflict == null || client == null) {
      return null;
    }
    final created = await _createConflictCopyOnHost(
      client: client,
      kbId: tab.kbId,
      originalRelPath: tab.relPath,
      rawContent: tab.workingRawContent,
    );
    if (created == null || _disposed) {
      return null;
    }
    await resolveConflictUseRemote(tabKey);
    await refreshTree(kbId: tab.kbId);
    final copyTab = await openNote(created.summary.relPath, kbId: tab.kbId);
    if (!_disposed) {
      state = state.copyWith(
        statusMessage: '已另存冲突副本：${created.summary.relPath}',
      );
    }
    return copyTab;
  }

  /// Flushes every queued offline pending draft on reconnect.
  ///
  /// If a draft hits `ErrorCode.conflict`, automatically creates a conflict
  /// copy `原名 (冲突 YYYY-MM-DD HH-mm).md` with zero data loss and notifies
  /// the user via [KbState.conflictCopyNotices].
  Future<void> flushPendingDrafts() async {
    if (_flushingDrafts || _disposed) {
      return;
    }
    final client = _activeClient;
    if (client == null) {
      return;
    }
    await offlineCache.hydrate();
    final drafts = offlineCache.pendingDrafts.values.toList(growable: false);
    if (drafts.isEmpty) {
      return;
    }
    _flushingDrafts = true;
    var needsTreeRefresh = false;

    try {
      for (final draft in drafts) {
        if (_disposed || _activeClient == null) {
          break;
        }
        final draftKey = KbOfflineCache.noteKeyFor(draft.kbId, draft.relPath);
        _inFlightOwnWrites.add(draftKey);
        try {
          final res = await client.updateNote(
            KbNoteUpdateParams(
              kbId: draft.kbId,
              relPath: draft.relPath,
              baseRevision: draft.baseRevision,
              rawContent: draft.rawContent,
              body: draft.rawContent == null ? draft.body : null,
              properties: draft.properties,
              noteType: draft.noteType,
              snapshotReason: KbSnapshotReason.manual,
            ),
          );
          _recordOwnWrittenRevision(draftKey, res.note.summary.revision);
          await offlineCache.cacheNote(draft.kbId, res.note);
          await offlineCache.removeDraft(draft.kbId, draft.relPath);
          final openTab = state.findTab(draft.kbId, draft.relPath);
          if (!_disposed && openTab != null) {
            _upsertTab(
              openTab.copyWith(
                note: res.note,
                workingRawContent: res.note.rawContent,
                workingProperties: Map<String, Object?>.unmodifiable(
                  _extractPropertiesMap(res.note.properties),
                ),
                workingNoteType: res.note.summary.noteType,
                clearWorkingNoteType: res.note.summary.noteType == null,
                isDirty: false,
                isOfflineCached: false,
                saveStatus: KbSaveStatus.saved,
                clearActiveConflict: true,
                hasPendingRemoteUpdate: false,
                clearRemotePendingRevision: true,
                clearSaveError: true,
                lastSavedAt: ref.read(clockProvider)(),
              ),
              activate: false,
            );
          }
        } on RpcRemoteException catch (err) {
          await _handleRpcFailure(err);
          if (err.code == ErrorCode.conflict) {
            final copyContent = draft.rawContent ?? draft.body ?? '';
            final createdCopy = await _createConflictCopyOnHost(
              client: client,
              kbId: draft.kbId,
              originalRelPath: draft.relPath,
              rawContent: copyContent,
            );
            if (createdCopy != null) {
              await offlineCache.removeDraft(draft.kbId, draft.relPath);
              needsTreeRefresh = true;
              final notice = KbConflictCopyNotice(
                kbId: draft.kbId,
                originalRelPath: draft.relPath,
                conflictCopyRelPath: createdCopy.summary.relPath,
                createdAtIso: ref.read(clockProvider)().toUtc().toIso8601String(),
              );
              // Refresh original open tab to latest remote state if open.
              try {
                final remoteRead = await client.readNote(
                  KbNoteReadParams(kbId: draft.kbId, relPath: draft.relPath),
                );
                await offlineCache.cacheNote(draft.kbId, remoteRead.note);
                final openTab = state.findTab(draft.kbId, draft.relPath);
                if (!_disposed && openTab != null) {
                  _upsertTab(
                    openTab.copyWith(
                      note: remoteRead.note,
                      workingRawContent: remoteRead.note.rawContent,
                      workingProperties: Map<String, Object?>.unmodifiable(
                        _extractPropertiesMap(remoteRead.note.properties),
                      ),
                      workingNoteType: remoteRead.note.summary.noteType,
                      clearWorkingNoteType:
                          remoteRead.note.summary.noteType == null,
                      isDirty: false,
                      isOfflineCached: false,
                      saveStatus: KbSaveStatus.saved,
                      clearActiveConflict: true,
                      hasPendingRemoteUpdate: false,
                      clearRemotePendingRevision: true,
                      editorReloadVersion: openTab.editorReloadVersion + 1,
                    ),
                    activate: false,
                  );
                }
              } catch (_) {}
              if (!_disposed) {
                state = state.copyWith(
                  conflictCopyNotices: List<KbConflictCopyNotice>.unmodifiable(
                    <KbConflictCopyNotice>[...state.conflictCopyNotices, notice],
                  ),
                  statusMessage:
                      '离线草稿发生冲突，已自动另存为「${createdCopy.summary.relPath}」',
                );
              }
            }
          } else {
            await offlineCache.enqueueDraft(
              draft.copyWith(lastError: describeError(err)),
            );
          }
        } catch (err) {
          if (_isOfflineTransportError(err)) {
            break;
          }
          await offlineCache.enqueueDraft(
            draft.copyWith(lastError: describeError(err)),
          );
        } finally {
          _inFlightOwnWrites.remove(draftKey);
        }
      }
      if (!_disposed) {
        state = state.copyWith(
          pendingDrafts: offlineCache.pendingDrafts,
          cachedNoteCount: offlineCache.cachedNoteCount,
        );
      }
      if (needsTreeRefresh && !_disposed) {
        await refreshTree();
      }
    } finally {
      _flushingDrafts = false;
    }
  }

  Future<KbNoteDetail?> _createConflictCopyOnHost({
    required KbRpcClient client,
    required KbId kbId,
    required String originalRelPath,
    required String rawContent,
  }) async {
    final now = ref.read(clockProvider)();
    for (var attempt = 1; attempt <= 20; attempt++) {
      final copyPath = buildKbConflictCopyRelPath(
        originalRelPath,
        now,
        duplicateIndex: attempt,
      );
      try {
        final created = await client.createNote(
          KbNoteCreateParams(
            kbId: kbId,
            relPath: copyPath,
            body: rawContent,
          ),
        );
        await offlineCache.cacheNote(kbId, created.note);
        return created.note;
      } on RpcRemoteException catch (err) {
        if (err.code == ErrorCode.conflict) {
          continue;
        }
        if (!_disposed) {
          state = state.copyWith(errorMessage: describeError(err));
        }
        return null;
      } catch (err) {
        if (!_disposed) {
          state = state.copyWith(errorMessage: describeError(err));
        }
        return null;
      }
    }
    return null;
  }

  /// Dismisses a conflict-copy notification banner after user acknowledgement.
  void dismissConflictCopyNotice(String conflictCopyRelPath) {
    final next = state.conflictCopyNotices
        .where((n) => n.conflictCopyRelPath != conflictCopyRelPath)
        .toList(growable: false);
    state = state.copyWith(conflictCopyNotices: next);
  }

  void clearStatusMessage() {
    state = state.copyWith(clearStatusMessage: true);
  }

  /// Reloads an open tab from Host when a remote update arrived while dirty.
  Future<void> reloadTabFromRemote(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final client = _activeClient;
    if (tab == null || client == null) {
      return;
    }
    try {
      final res = await client.readNote(
        KbNoteReadParams(kbId: tab.kbId, relPath: tab.relPath),
      );
      await offlineCache.cacheNote(tab.kbId, res.note);
      await offlineCache.removeDraft(tab.kbId, tab.relPath);
      if (!_disposed) {
        _upsertTab(
          tab.copyWith(
            note: res.note,
            workingRawContent: res.note.rawContent,
            workingProperties: Map<String, Object?>.unmodifiable(
              _extractPropertiesMap(res.note.properties),
            ),
            workingNoteType: res.note.summary.noteType,
            clearWorkingNoteType: res.note.summary.noteType == null,
            isDirty: false,
            isOfflineCached: false,
            saveStatus: KbSaveStatus.saved,
            clearActiveConflict: true,
            hasPendingRemoteUpdate: false,
            clearRemotePendingRevision: true,
            editorReloadVersion: tab.editorReloadVersion + 1,
          ),
          activate: false,
        );
      }
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Browser CRUD: create, createFolder, rename (auto-refactor), delete, trash
  // ---------------------------------------------------------------------------

  Future<KbOpenTab?> createNote({
    required String relPath,
    String? title,
    String body = '',
    String? noteType,
    List<String> tags = const <String>[],
  }) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      state = state.copyWith(errorMessage: '请先连接主机后再新建笔记。');
      return null;
    }
    var cleanPath = relPath.trim().replaceAll('\\', '/');
    while (cleanPath.startsWith('/')) {
      cleanPath = cleanPath.substring(1);
    }
    if (cleanPath.isEmpty) {
      return null;
    }
    if (!cleanPath.toLowerCase().endsWith('.md')) {
      cleanPath = '$cleanPath.md';
    }
    final cleanTitle = title?.trim();
    try {
      final res = await client.createNote(
        KbNoteCreateParams(
          kbId: kbId,
          relPath: cleanPath,
          title: cleanTitle != null && cleanTitle.isNotEmpty
              ? cleanTitle
              : null,
          body: body,
          noteType: noteType,
          tags: tags,
        ),
      );
      final createdKey = '$kbId::${res.note.summary.relPath}';
      _lastOwnWrittenRevision[createdKey] = res.note.summary.revision;
      await offlineCache.cacheNote(kbId, res.note);
      await refreshTree(kbId: kbId);
      return openNote(res.note.summary.relPath, kbId: kbId);
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Creates an Obsidian-style blank note (`未命名.md`, deduplicating
  /// `未命名 2.md`, `未命名 3.md`, ...) with completely empty body and zero
  /// YAML boilerplate, opening it immediately for Inline Title editing.
  Future<KbOpenTab?> createBlankNote({String? folderPrefix}) async {
    final existing = <String>{};
    void collect(List<KbTreeNode> nodes) {
      for (final node in nodes) {
        if (node.kind == KbTreeNodeKind.note) {
          existing.add(node.relPath.toLowerCase());
        }
        if (node.children.isNotEmpty) {
          collect(node.children);
        }
      }
    }

    collect(state.treeNodes);
    var prefix = (folderPrefix ?? '').trim().replaceAll('\\', '/');
    while (prefix.startsWith('/')) {
      prefix = prefix.substring(1);
    }
    while (prefix.endsWith('/')) {
      prefix = prefix.substring(0, prefix.length - 1);
    }

    String buildCandidate(int index) {
      final name = index == 1 ? '未命名.md' : '未命名 $index.md';
      return prefix.isEmpty ? name : '$prefix/$name';
    }

    var idx = 1;
    var candidate = buildCandidate(idx);
    while (existing.contains(candidate.toLowerCase())) {
      idx += 1;
      candidate = buildCandidate(idx);
    }
    return createNote(relPath: candidate, body: '');
  }

  /// Commits an Inline Title edit on [tabKey] via `kb.note.rename` keeping the
  /// exact same parent folder and `.md` extension, auto-refactoring backlinks.
  Future<KbNoteRenameResult?> renameTabInlineTitle(
    String tabKey,
    String nextTitle,
  ) async {
    final tab = _tabByKey(tabKey);
    if (tab == null) {
      return null;
    }
    var clean = nextTitle.trim().replaceAll('/', ' ').replaceAll('\\', ' ');
    if (clean.toLowerCase().endsWith('.md')) {
      clean = clean.substring(0, clean.length - 3).trim();
    }
    if (clean.isEmpty || clean == tab.title) {
      return null;
    }
    final folder = tab.folderPath;
    final toRelPath = folder.isEmpty ? '$clean.md' : '$folder/$clean.md';
    return renameNote(
      fromRelPath: tab.relPath,
      toRelPath: toRelPath,
      updateLinks: true,
    );
  }

  /// Creates a new folder inside the active KB by initializing a blank note.
  Future<KbOpenTab?> createFolder(String folderPath) async {
    var clean = folderPath.trim().replaceAll('\\', '/');
    while (clean.startsWith('/')) {
      clean = clean.substring(1);
    }
    while (clean.endsWith('/')) {
      clean = clean.substring(0, clean.length - 1);
    }
    if (clean.isEmpty) {
      return null;
    }
    return createBlankNote(folderPrefix: clean);
  }

  /// Renames/moves a note via `kb.note.rename`, triggering Host-side backlink
  /// auto-refactoring and updating open tabs seamlessly.
  Future<KbNoteRenameResult?> renameNote({
    required String fromRelPath,
    required String toRelPath,
    bool updateLinks = true,
  }) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return null;
    }
    var cleanTo = toRelPath.trim().replaceAll('\\', '/');
    while (cleanTo.startsWith('/')) {
      cleanTo = cleanTo.substring(1);
    }
    if (cleanTo.isEmpty) {
      return null;
    }
    if (!cleanTo.toLowerCase().endsWith('.md')) {
      cleanTo = '$cleanTo.md';
    }
    try {
      final openTab = state.findTab(kbId, fromRelPath);
      final res = await client.renameNote(
        KbNoteRenameParams(
          kbId: kbId,
          fromRelPath: fromRelPath,
          toRelPath: cleanTo,
          baseRevision: openTab?.baseRevision,
          updateLinks: updateLinks,
        ),
      );
      await offlineCache.removeCachedNote(kbId, fromRelPath);
      await offlineCache.cacheNote(kbId, res.note);

      if (!_disposed) {
        final latestTab = state.findTab(kbId, fromRelPath);
        if (latestTab != null) {
          final oldKey = latestTab.key;
          final hadPendingAutosave =
              _autosaveTimers.remove(oldKey)?.isActive ?? false;
          final renamedTab = latestTab.copyWith(
            relPath: res.note.summary.relPath,
            note: res.note,
            workingRawContent: latestTab.isDirty
                ? latestTab.workingRawContent
                : res.note.rawContent,
            editorReloadVersion: latestTab.isDirty
                ? latestTab.editorReloadVersion
                : latestTab.editorReloadVersion + 1,
          );
          if (renamedTab.key != oldKey) {
            _autosaveTimers.remove(renamedTab.key)?.cancel();
            _lastOwnWrittenRevision.remove(oldKey);
            _inFlightOwnWrites.remove(oldKey);
          }
          // Overwrite (not max) so a recreated/renamed note at a lower revision
          // than a previously deleted note with the same path stays accurate.
          _lastOwnWrittenRevision[renamedTab.key] = res.note.summary.revision;
          // Deduplicate any stale/zombie tab already carrying `renamedTab.key`
          // so `openTabs` never holds duplicate keys with conflicting revisions.
          final nextTabs = <KbOpenTab>[
            for (final t in state.openTabs)
              if (t.key == oldKey)
                renamedTab
              else if (t.key != renamedTab.key)
                t,
          ];
          state = state.copyWith(
            openTabs: List<KbOpenTab>.unmodifiable(nextTabs),
            activeTabKey: state.activeTabKey == oldKey
                ? renamedTab.key
                : state.activeTabKey,
          );
          if (latestTab.isDirty || hadPendingAutosave) {
            _scheduleAutosave(renamedTab.key);
          }
        }
      }

      if (!_disposed) {
        final backlinkMsg = res.updatedBacklinks > 0
            ? '，已自动更新 ${res.updatedBacklinks} 处双链引用'
            : '';
        state = state.copyWith(
          statusMessage: '已重命名为 ${res.note.summary.relPath}$backlinkMsg',
        );
      }
      await refreshTree(kbId: kbId);
      if (state.activeTab != null) {
        unawaited(loadInspectorForActiveTab());
      }
      return res;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Soft-deletes a note into the KB Trash via `kb.note.delete`.
  Future<bool> deleteNote(String relPath) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return false;
    }
    try {
      final openTab = state.findTab(kbId, relPath);
      await client.deleteNote(
        KbNoteDeleteParams(
          kbId: kbId,
          relPath: relPath,
          baseRevision: openTab?.baseRevision,
        ),
      );
      final deletedKey = '$kbId::$relPath';
      _lastOwnWrittenRevision.remove(deletedKey);
      _inFlightOwnWrites.remove(deletedKey);
      await offlineCache.removeCachedNote(kbId, relPath);
      await offlineCache.removeDraft(kbId, relPath);
      if (openTab != null) {
        closeTab(openTab.key);
      }
      await Future.wait<void>(<Future<void>>[
        refreshTree(kbId: kbId),
        loadTrash(kbId: kbId),
      ]);
      if (!_disposed) {
        state = state.copyWith(
          pendingDrafts: offlineCache.pendingDrafts,
          statusMessage: '已移入回收站：$relPath',
        );
      }
      return true;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  Future<void> loadTrash({KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return;
    }
    if (!_disposed && state.activeKbId == targetKbId) {
      state = state.copyWith(isLoadingTrash: true);
    }
    try {
      final res = await client.listTrash(KbTrashListParams(kbId: targetKbId));
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          trashItems: List<KbTrashItem>.unmodifiable(res.items),
          isLoadingTrash: false,
        );
      }
    } catch (_) {
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(isLoadingTrash: false);
      }
    }
  }

  Future<bool> restoreTrashItem(KbTrashId trashId) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return false;
    }
    try {
      final res = await client.restoreNote(
        KbNoteRestoreParams(kbId: kbId, trashId: trashId),
      );
      await Future.wait<void>(<Future<void>>[
        refreshTree(kbId: kbId),
        loadTrash(kbId: kbId),
      ]);
      if (!_disposed) {
        state = state.copyWith(statusMessage: '已从回收站恢复：${res.relPath}');
      }
      return res.restored;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  Future<int> purgeTrashItem({KbTrashId? trashId}) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return 0;
    }
    try {
      final res = await client.purgeTrash(
        KbTrashPurgeParams(kbId: kbId, trashId: trashId),
      );
      await loadTrash(kbId: kbId);
      if (!_disposed) {
        state = state.copyWith(
          statusMessage: trashId != null
              ? '已彻底清除 1 项回收站条目'
              : '已清空回收站（共 ${res.purgedCount} 项）',
        );
      }
      return res.purgedCount;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return 0;
    }
  }

  // ---------------------------------------------------------------------------
  // Search, Bookmarks, Daily Note
  // ---------------------------------------------------------------------------

  Future<void> searchNotes({
    String? text,
    String? folderPrefix,
    bool clearFolder = false,
    String? tag,
    bool clearTag = false,
    String? noteType,
    bool clearType = false,
  }) async {
    final kbId = state.activeKbId;
    final nextText = text ?? state.searchQueryText;
    final nextFolder = clearFolder
        ? null
        : (folderPrefix ?? state.searchFolderPrefix);
    final nextTag = clearTag ? null : (tag ?? state.searchTagFilter);
    final nextType = clearType ? null : (noteType ?? state.searchTypeFilter);

    state = state.copyWith(
      searchQueryText: nextText,
      searchFolderPrefix: nextFolder,
      clearSearchFolderPrefix: nextFolder == null,
      searchTagFilter: nextTag,
      clearSearchTagFilter: nextTag == null,
      searchTypeFilter: nextType,
      clearSearchTypeFilter: nextType == null,
      isSearching: true,
      clearErrorMessage: true,
    );

    final client = _activeClient;
    if (kbId == null || client == null) {
      // Offline lightweight fallback across cached notes.
      final q = nextText.trim().toLowerCase();
      final offlineHits = <KbSearchHit>[];
      for (final cached in offlineCache.recentNotesNewestFirst) {
        if (cached.kbId != kbId) {
          continue;
        }
        final note = cached.detail.summary;
        if (nextTag != null && !note.tags.contains(nextTag)) {
          continue;
        }
        if (nextType != null && note.noteType != nextType) {
          continue;
        }
        if (nextFolder != null && !note.relPath.startsWith(nextFolder)) {
          continue;
        }
        if (q.isEmpty ||
            note.title.toLowerCase().contains(q) ||
            cached.detail.body.toLowerCase().contains(q)) {
          offlineHits.add(
            KbSearchHit(
              kbId: kbId ?? cached.kbId,
              note: note,
              score: 1.0,
              snippet: cached.detail.body.length > 100
                  ? '${cached.detail.body.substring(0, 100)}…'
                  : cached.detail.body,
            ),
          );
        }
      }
      state = state.copyWith(
        searchHits: List<KbSearchHit>.unmodifiable(offlineHits),
        isSearching: false,
      );
      return;
    }

    try {
      final res = await client.search(
        KbSearchParams(
          kbId: kbId,
          query: KbSearchQuery(
            text: nextText.trim().isEmpty ? null : nextText.trim(),
            folderPrefix: nextFolder,
            tags: nextTag != null ? <String>[nextTag] : const <String>[],
            noteTypes: nextType != null ? <String>[nextType] : const <String>[],
            limit: KbConstants.defaultSearchLimit,
          ),
        ),
      );
      if (!_disposed && state.activeKbId == kbId) {
        state = state.copyWith(
          searchHits: List<KbSearchHit>.unmodifiable(res.hits),
          isSearching: false,
        );
      }
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(
          isSearching: false,
          errorMessage: describeError(err),
        );
      }
    }
  }

  Future<void> loadBookmarks({KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return;
    }
    try {
      final res = await client.listBookmarks(
        KbBookmarksListParams(kbId: targetKbId),
      );
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          bookmarks: List<KbBookmarkItem>.unmodifiable(res.items),
        );
      }
    } catch (_) {}
  }

  Future<void> toggleBookmark({required String relPath, String? title}) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return;
    }
    final exists = state.bookmarks.any((b) => b.target == relPath);
    final nextItems = exists
        ? state.bookmarks.where((b) => b.target != relPath).toList()
        : <KbBookmarkItem>[
            ...state.bookmarks,
            KbBookmarkItem(kind: 'note', target: relPath, title: title),
          ];
    try {
      final res = await client.setBookmarks(
        KbBookmarksSetParams(kbId: kbId, items: nextItems),
      );
      if (!_disposed && state.activeKbId == kbId) {
        state = state.copyWith(
          bookmarks: List<KbBookmarkItem>.unmodifiable(res.items),
          statusMessage: exists ? '已取消书签' : '已加入书签',
        );
      }
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
    }
  }

  Future<KbOpenTab?> openDailyNote({String? date}) async {
    final kbId = state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      state = state.copyWith(errorMessage: '请先连接主机后再打开今日日记。');
      return null;
    }
    try {
      final res = await client.openDaily(
        KbDailyOpenParams(kbId: kbId, date: date, createIfMissing: true),
      );
      await offlineCache.cacheNote(kbId, res.note);
      if (res.created) {
        await refreshTree(kbId: kbId);
      }
      final tab = await openNote(res.note.summary.relPath, kbId: kbId);
      if (!_disposed && res.created) {
        state = state.copyWith(
          statusMessage: '已创建今日日记：${res.note.summary.relPath}',
        );
      }
      return tab;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  // ---------------------------------------------------------------------------
  // Context Inspector: Backlinks, Outlinks, History Diff & 1-click Restore
  // ---------------------------------------------------------------------------

  Future<void> loadInspectorForActiveTab() async {
    final tab = state.activeTab;
    final client = _activeClient;
    if (tab == null || client == null) {
      return;
    }
    final tabKey = tab.key;
    state = state.copyWith(isLoadingLinks: true, isLoadingHistory: true);

    await Future.wait<void>(<Future<void>>[
      () async {
        try {
          final results = await Future.wait<Object>(<Future<Object>>[
            client.backlinks(
              KbLinksBacklinksParams(
                kbId: tab.kbId,
                noteKey: tab.note.summary.noteKey,
                relPath: tab.relPath,
              ),
            ),
            client.outlinks(
              KbLinksOutlinksParams(
                kbId: tab.kbId,
                noteKey: tab.note.summary.noteKey,
                relPath: tab.relPath,
              ),
            ),
          ]);
          if (_disposed || state.activeTabKey != tabKey) {
            return;
          }
          final bl = results[0] as KbLinksBacklinksResult;
          final ol = results[1] as KbLinksOutlinksResult;
          state = state.copyWith(
            backlinks: List<KbBacklinkItem>.unmodifiable(bl.backlinks),
            outlinks: List<KbOutlinkItem>.unmodifiable(ol.outlinks),
            isLoadingLinks: false,
          );
        } catch (_) {
          if (!_disposed && state.activeTabKey == tabKey) {
            state = state.copyWith(isLoadingLinks: false);
          }
        }
      }(),
      () async {
        try {
          final hist = await client.listHistory(
            KbHistoryListParams(
              kbId: tab.kbId,
              noteKey: tab.note.summary.noteKey,
              relPath: tab.relPath,
              limit: 50,
            ),
          );
          if (_disposed || state.activeTabKey != tabKey) {
            return;
          }
          state = state.copyWith(
            historySnapshots: List<KbSnapshotSummary>.unmodifiable(
              hist.snapshots,
            ),
            isLoadingHistory: false,
          );
        } catch (_) {
          if (!_disposed && state.activeTabKey == tabKey) {
            state = state.copyWith(isLoadingHistory: false);
          }
        }
      }(),
    ]);
  }

  Future<KbHistoryDiffResult?> loadHistoryDiff(
    KbSnapshotId snapshotId, {
    KbSnapshotId? againstSnapshotId,
  }) async {
    final tab = state.activeTab;
    final client = _activeClient;
    if (tab == null || client == null) {
      return null;
    }
    state = state.copyWith(isLoadingHistoryDiff: true);
    try {
      final res = await client.diffHistory(
        KbHistoryDiffParams(
          kbId: tab.kbId,
          snapshotId: snapshotId,
          againstSnapshotId: againstSnapshotId,
        ),
      );
      if (!_disposed) {
        state = state.copyWith(
          activeHistoryDiff: res,
          isLoadingHistoryDiff: false,
        );
      }
      return res;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(
          isLoadingHistoryDiff: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  Future<bool> restoreHistorySnapshot(KbSnapshotId snapshotId) async {
    final tab = state.activeTab;
    final client = _activeClient;
    if (tab == null || client == null) {
      return false;
    }
    try {
      final res = await client.restoreHistory(
        KbHistoryRestoreParams(kbId: tab.kbId, snapshotId: snapshotId),
      );
      await reloadTabFromRemote(tab.key);
      await loadInspectorForActiveTab();
      if (!_disposed) {
        state = state.copyWith(
          clearActiveHistoryDiff: true,
          statusMessage: '已恢复历史快照（共恢复 ${res.restoredCount} 篇笔记）',
        );
      }
      return res.restoredCount > 0;
    } catch (err) {
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  /// Reorders a heading section in the active tab via the interactive Outline.
  void reorderActiveOutlineHeading(int fromIndex, int toIndex) {
    final tab = state.activeTab;
    if (tab == null) {
      return;
    }
    final nextRaw = reorderKbOutlineSection(
      tab.workingRawContent,
      fromIndex,
      toIndex,
    );
    if (nextRaw == tab.workingRawContent) {
      return;
    }
    editTabContent(tab.key, nextRaw);
    final updated = _tabByKey(tab.key);
    if (updated != null) {
      _upsertTab(
        updated.copyWith(editorReloadVersion: updated.editorReloadVersion + 1),
        activate: false,
      );
    }
  }

  // ---------------------------------------------------------------------------
  // Chunked 32 KiB Asset Transfer + SHA-256 LRU Cache
  // ---------------------------------------------------------------------------

  /// Downloads an asset respecting `KbConstants.assetMaxChunkBytes` (32 KiB)
  /// and skipping transfer via `ifNoneMatchSha256` whenever the SHA-256 LRU
  /// cache already holds the exact payload.
  Future<KbLoadedAsset?> fetchAssetBytes({
    required KbId kbId,
    required String relPath,
  }) async {
    await assetCache.hydrate();
    final cachedSha = assetCache.cachedShaForPath(kbId, relPath);
    final client = _activeClient;

    if (client == null) {
      if (cachedSha == null) {
        return null;
      }
      final cachedBytes = await assetCache.getBySha256(cachedSha);
      final meta = assetCache.peekMeta(cachedSha);
      if (cachedBytes == null || meta == null) {
        return null;
      }
      return KbLoadedAsset(
        bytes: cachedBytes,
        summary: KbAssetSummary(
          relPath: relPath,
          mimeType: meta.mimeType,
          byteSize: meta.byteSize,
          sha256: meta.sha256,
        ),
        fromCache: true,
      );
    }

    final first = await client.readAssetChunk(
      KbAssetReadChunkParams(
        kbId: kbId,
        relPath: relPath,
        offset: 0,
        maxBytes: KbConstants.assetMaxChunkBytes,
        ifNoneMatchSha256: cachedSha,
      ),
    );

    if (first.notModified && cachedSha != null) {
      final cachedBytes = await assetCache.getBySha256(cachedSha);
      if (cachedBytes != null) {
        await assetCache.touchPath(
          kbId: kbId,
          relPath: relPath,
          sha256: cachedSha,
        );
        if (!_disposed) {
          state = state.copyWith(assetCacheBytes: assetCache.totalBytes);
        }
        return KbLoadedAsset(
          bytes: cachedBytes,
          summary: first.asset,
          fromCache: true,
        );
      }
      // Cache blob missing on disk; re-fetch cleanly without ifNoneMatchSha256.
      return _downloadAssetUnconditional(
        client: client,
        kbId: kbId,
        relPath: relPath,
      );
    }

    final buffer = BytesBuilder(copy: false);
    if (first.dataBase64.isNotEmpty) {
      buffer.add(base64Decode(first.dataBase64));
    }
    var hasMore = first.hasMore;
    var nextOffset = first.nextOffset ?? first.chunkBytes;
    var summary = first.asset;

    while (hasMore) {
      final chunk = await client.readAssetChunk(
        KbAssetReadChunkParams(
          kbId: kbId,
          relPath: relPath,
          offset: nextOffset,
          maxBytes: KbConstants.assetMaxChunkBytes,
        ),
      );
      if (chunk.dataBase64.isNotEmpty) {
        buffer.add(base64Decode(chunk.dataBase64));
      }
      summary = chunk.asset;
      hasMore = chunk.hasMore;
      nextOffset = chunk.nextOffset ?? (nextOffset + chunk.chunkBytes);
      if (chunk.chunkBytes == 0 && hasMore) {
        break;
      }
    }

    final assembled = buffer.takeBytes();
    final actualSha = kbSha256Hex(assembled);
    if (summary.sha256.isNotEmpty &&
        actualSha.toLowerCase() != summary.sha256.toLowerCase()) {
      throw StateError(
        'Asset SHA-256 mismatch for "$relPath": expected ${summary.sha256}, got $actualSha.',
      );
    }

    await assetCache.put(
      kbId: kbId,
      relPath: relPath,
      sha256: summary.sha256.isNotEmpty ? summary.sha256 : actualSha,
      mimeType: summary.mimeType,
      bytes: assembled,
    );
    if (!_disposed) {
      state = state.copyWith(assetCacheBytes: assetCache.totalBytes);
    }

    return KbLoadedAsset(bytes: assembled, summary: summary, fromCache: false);
  }

  Future<KbLoadedAsset?> _downloadAssetUnconditional({
    required KbRpcClient client,
    required KbId kbId,
    required String relPath,
  }) async {
    final buffer = BytesBuilder(copy: false);
    var offset = 0;
    var hasMore = true;
    KbAssetSummary? summary;

    while (hasMore) {
      final chunk = await client.readAssetChunk(
        KbAssetReadChunkParams(
          kbId: kbId,
          relPath: relPath,
          offset: offset,
          maxBytes: KbConstants.assetMaxChunkBytes,
        ),
      );
      if (chunk.dataBase64.isNotEmpty) {
        buffer.add(base64Decode(chunk.dataBase64));
      }
      summary = chunk.asset;
      hasMore = chunk.hasMore;
      offset = chunk.nextOffset ?? (offset + chunk.chunkBytes);
      if (chunk.chunkBytes == 0 && hasMore) {
        break;
      }
    }
    if (summary == null) {
      return null;
    }
    final assembled = buffer.takeBytes();
    final actualSha = kbSha256Hex(assembled);
    await assetCache.put(
      kbId: kbId,
      relPath: relPath,
      sha256: summary.sha256.isNotEmpty ? summary.sha256 : actualSha,
      mimeType: summary.mimeType,
      bytes: assembled,
    );
    if (!_disposed) {
      state = state.copyWith(assetCacheBytes: assetCache.totalBytes);
    }
    return KbLoadedAsset(bytes: assembled, summary: summary, fromCache: false);
  }

  /// Uploads an asset in `<= 32768`-byte chunks (`KbConstants.assetMaxChunkBytes`)
  /// with full SHA-256 verification and immediate LRU cache warming.
  Future<KbAssetSummary?> uploadAssetBytes({
    required KbId kbId,
    required String fileName,
    required String mimeType,
    required Uint8List bytes,
  }) async {
    final client = _activeClient;
    if (client == null) {
      state = state.copyWith(errorMessage: '请先连接主机后再上传图片资源。');
      return null;
    }
    final sha256 = kbSha256Hex(bytes);
    final uploadId =
        'up_${ref.read(uuidGeneratorProvider)().replaceAll('-', '')}';
    final totalBytes = bytes.length;
    const chunkCap = KbConstants.assetMaxChunkBytes;

    KbAssetSummary? uploaded;
    if (totalBytes == 0) {
      final res = await client.uploadAssetChunk(
        KbAssetUploadChunkParams(
          kbId: kbId,
          uploadId: uploadId,
          fileName: fileName,
          mimeType: mimeType,
          offset: 0,
          totalBytes: 0,
          isFinal: true,
          sha256: sha256,
          dataBase64: '',
        ),
      );
      uploaded = res.asset;
    } else {
      var offset = 0;
      while (offset < totalBytes) {
        final end = (offset + chunkCap) > totalBytes
            ? totalBytes
            : (offset + chunkCap);
        final slice = Uint8List.sublistView(bytes, offset, end);
        final isFinal = end == totalBytes;
        final res = await client.uploadAssetChunk(
          KbAssetUploadChunkParams(
            kbId: kbId,
            uploadId: uploadId,
            fileName: fileName,
            mimeType: mimeType,
            offset: offset,
            totalBytes: totalBytes,
            isFinal: isFinal,
            sha256: sha256,
            dataBase64: base64Encode(slice),
          ),
        );
        if (isFinal) {
          uploaded = res.asset;
        }
        offset = end;
      }
    }

    if (uploaded != null) {
      await assetCache.put(
        kbId: kbId,
        relPath: uploaded.relPath,
        sha256: uploaded.sha256.isNotEmpty ? uploaded.sha256 : sha256,
        mimeType: uploaded.mimeType,
        bytes: bytes,
      );
      if (!_disposed) {
        state = state.copyWith(
          assetCacheBytes: assetCache.totalBytes,
          statusMessage: '已上传资源：${uploaded.relPath}',
        );
      }
      unawaited(refreshTree(kbId: kbId));
    }
    return uploaded;
  }

  // ---------------------------------------------------------------------------
  // Real-Time Notification Dispatch (`kb.changed`, `kb.noteChanged`, `kb.schemaChanged`)
  // ---------------------------------------------------------------------------

  void _handleNotification(KbNotificationEvent event) {
    if (_disposed) {
      return;
    }
    switch (event) {
      case KbChangedEvent(:final params):
        if (params.kind == KbChangeKind.unregistered &&
            state.activeKbId == params.kbId) {
          unawaited(refreshKbs());
        } else {
          unawaited(refreshKbs());
        }
      case KbNoteChangedEvent(:final params):
        unawaited(_handleNoteChanged(params));
      case KbSchemaChangedEvent(:final params):
        if (state.activeKbId == params.kbId) {
          unawaited(_loadTypesBestEffort(params.kbId));
        }
    }
  }

  Future<void> _handleNoteChanged(KbNoteChangedParams params) async {
    if (state.activeKbId == params.kbId) {
      unawaited(refreshTree(kbId: params.kbId));
      unawaited(_refreshTagsBestEffort(params.kbId));
    }

    if (params.kind == KbNoteChangeKind.deleted) {
      final deletedKey = '${params.kbId}::${params.relPath}';
      _lastOwnWrittenRevision.remove(deletedKey);
      _inFlightOwnWrites.remove(deletedKey);
      await offlineCache.removeCachedNote(params.kbId, params.relPath);
      if (_disposed) {
        return;
      }
      final existing = state.findTab(params.kbId, params.relPath);
      if (existing != null) {
        if (!existing.isDirty) {
          closeTab(existing.key);
        } else {
          _upsertTab(
            existing.copyWith(
              hasPendingRemoteUpdate: true,
              saveError: '远端已删除此笔记',
            ),
            activate: false,
          );
        }
      }
      if (!_disposed && existing != null) {
        state = state.copyWith(
          cachedNoteCount: offlineCache.cachedNoteCount,
          statusMessage: '远端已删除笔记：${params.relPath}',
        );
      } else if (!_disposed) {
        state = state.copyWith(cachedNoteCount: offlineCache.cachedNoteCount);
      }
      return;
    }

    KbOpenTab? matched;
    if (params.kind == KbNoteChangeKind.renamed &&
        params.previousRelPath != null) {
      matched = state.findTab(params.kbId, params.previousRelPath!);
    }
    matched ??= state.findTab(params.kbId, params.relPath);
    if (matched == null) {
      return;
    }

    final isAlreadyAtRenamedPath =
        params.kind == KbNoteChangeKind.renamed &&
        matched.relPath == params.relPath;
    if (params.revision <= matched.baseRevision &&
        (params.kind != KbNoteChangeKind.renamed || isAlreadyAtRenamedPath)) {
      return;
    }

    // Suppress own-echo notifications from our in-flight or just-completed
    // saves / renames / offline draft flushes so a stale "remote update" banner
    // never flashes immediately after our own write succeeds.
    final lastOwnRev = _lastOwnWrittenRevision[matched.key];
    if (params.kind != KbNoteChangeKind.renamed || isAlreadyAtRenamedPath) {
      if (lastOwnRev != null && params.revision <= lastOwnRev) {
        return;
      }
      if (_inFlightOwnWrites.contains(matched.key) &&
          params.revision == matched.baseRevision + 1) {
        return;
      }
    }

    if (matched.isDirty) {
      // Never clobber unsaved local edits; flag remote update clearly.
      _upsertTab(
        matched.copyWith(
          hasPendingRemoteUpdate: true,
          remotePendingRevision: params.revision,
        ),
        activate: false,
      );
      return;
    }

    // Clean tab -> seamless real-time hot-reload!
    final client = _activeClient;
    if (client == null) {
      return;
    }
    try {
      final read = await client.readNote(
        KbNoteReadParams(kbId: params.kbId, relPath: params.relPath),
      );
      await offlineCache.cacheNote(params.kbId, read.note);
      if (_disposed) {
        return;
      }
      final current = _tabByKey(matched.key);
      if (current == null || current.isDirty) {
        return;
      }
      final oldKey = current.key;
      final refreshed = current.copyWith(
        relPath: read.note.summary.relPath,
        note: read.note,
        workingRawContent: read.note.rawContent,
        workingProperties: Map<String, Object?>.unmodifiable(
          _extractPropertiesMap(read.note.properties),
        ),
        workingNoteType: read.note.summary.noteType,
        clearWorkingNoteType: read.note.summary.noteType == null,
        hasPendingRemoteUpdate: false,
        clearRemotePendingRevision: true,
        clearActiveConflict: true,
        saveStatus: KbSaveStatus.saved,
        editorReloadVersion: current.editorReloadVersion + 1,
      );
      if (refreshed.key != oldKey) {
        _autosaveTimers.remove(refreshed.key)?.cancel();
        _lastOwnWrittenRevision.remove(oldKey);
        _inFlightOwnWrites.remove(oldKey);
      }
      final nextTabs = <KbOpenTab>[
        for (final t in state.openTabs)
          if (t.key == oldKey)
            refreshed
          else if (t.key != refreshed.key)
            t,
      ];
      state = state.copyWith(
        openTabs: List<KbOpenTab>.unmodifiable(nextTabs),
        activeTabKey: state.activeTabKey == oldKey
            ? refreshed.key
            : state.activeTabKey,
        cachedNoteCount: offlineCache.cachedNoteCount,
      );
      if (state.activeTabKey == refreshed.key) {
        unawaited(loadInspectorForActiveTab());
      }
    } catch (_) {}
  }

  // ---------------------------------------------------------------------------
  // Internal helpers
  // ---------------------------------------------------------------------------

  KbOpenTab? _tabByKey(String tabKey) {
    for (final tab in state.openTabs) {
      if (tab.key == tabKey) {
        return tab;
      }
    }
    return null;
  }

  void _upsertTab(KbOpenTab tab, {required bool activate}) {
    var replaced = false;
    final nextTabs = <KbOpenTab>[];
    for (final existing in state.openTabs) {
      if (existing.key == tab.key) {
        if (!replaced) {
          nextTabs.add(tab);
          replaced = true;
        }
      } else {
        nextTabs.add(existing);
      }
    }
    if (!replaced) {
      nextTabs.add(tab);
    }
    state = state.copyWith(
      openTabs: List<KbOpenTab>.unmodifiable(nextTabs),
      activeTabKey: activate ? tab.key : (state.activeTabKey ?? tab.key),
    );
  }

  Future<KbConflictDetail?> _extractConflictDetail({
    required RpcRemoteException err,
    required KbId kbId,
    required String relPath,
    required int expectedRevision,
  }) async {
    final raw = err.details;
    if (raw is Map<String, Object?>) {
      try {
        return KbConflictDetail.fromJson(raw);
      } catch (_) {}
    } else if (raw is Map<Object?, Object?>) {
      try {
        return KbConflictDetail.fromJson(raw.cast<String, Object?>());
      } catch (_) {}
    }
    // Fallback: fetch latest remote note from Host so user can still resolve.
    final client = _activeClient;
    if (client == null) {
      return null;
    }
    try {
      final read = await client.readNote(
        KbNoteReadParams(kbId: kbId, relPath: relPath),
      );
      return KbConflictDetail(
        kbId: kbId,
        noteKey: read.note.summary.noteKey,
        relPath: read.note.summary.relPath,
        expectedRevision: expectedRevision,
        currentRevision: read.note.summary.revision,
        remoteNote: read.note,
      );
    } catch (_) {
      return null;
    }
  }

  void _cancelAllAutosaveTimers() {
    for (final timer in _autosaveTimers.values) {
      timer.cancel();
    }
    _autosaveTimers.clear();
  }

  Future<void> _handleRpcFailure(Object err) async {
    if (err is RpcRemoteException && err.code == ErrorCode.deviceRevoked) {
      final hostId = state.hostId ?? ref.read(connectionProvider).activeHostId;
      if (hostId != null) {
        await ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId);
      }
    }
  }
}

bool _isOfflineTransportError(Object err) {
  if (err is RpcClientException) {
    return err.code == RpcClientErrorCode.disconnected ||
        err.code == RpcClientErrorCode.closed ||
        err.code == RpcClientErrorCode.timeout ||
        err.code == RpcClientErrorCode.transportError;
  }
  return false;
}

Map<String, Object?> _extractPropertiesMap(Object? raw) {
  if (raw is Map<String, Object?>) {
    return Map<String, Object?>.of(raw);
  }
  if (raw is Map<Object?, Object?>) {
    return raw.cast<String, Object?>();
  }
  return <String, Object?>{};
}

int _countTreeNotes(List<KbTreeNode> nodes) {
  var count = 0;
  for (final n in nodes) {
    if (n.kind == KbTreeNodeKind.note) {
      count += 1;
    }
    if (n.children.isNotEmpty) {
      count += _countTreeNotes(n.children);
    }
  }
  return count;
}

/// Global Riverpod provider for the Mobile Knowledge Base workspace.
final NotifierProvider<KbNotifier, KbState> kbProvider =
    NotifierProvider<KbNotifier, KbState>(KbNotifier.new);
