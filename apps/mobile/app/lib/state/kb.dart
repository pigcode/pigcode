import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import '../features/kb/kb_asset_cache.dart';
import '../features/kb/kb_local_store.dart';
import '../features/kb/kb_offline_cache.dart';
import '../features/kb/kb_personal.dart';
import '../features/kb/kb_sha256.dart';
import '../features/kb/kb_task_date.dart';
import '../features/kb_poc/document_model.dart' as markdown;
import '../features/kb_poc/editor_controller.dart';
import 'providers.dart'
    show
        HostConnectionState,
        clockProvider,
        connectionProvider,
        secureStoreProvider,
        uuidGeneratorProvider;

export '../features/kb/kb_asset_cache.dart';
export '../features/kb/kb_local_store.dart';
export '../features/kb/kb_offline_cache.dart';
export '../features/kb/kb_personal.dart';
export '../features/kb/kb_sha256.dart';
export '../features/kb/kb_task_date.dart';

part 'kb_actions.dart';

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
/// methods. None of the 9 `desktop_only` management methods (`kb.create`,
/// `kb.register`, `kb.unregister`, `kb.configure`, `kb.mountProject`,
/// `kb.unmountProject`, `kb.reindex`, `kb.importExternal`, `kb.ask.install`)
/// exist on this API.
abstract interface class KbRpcClient {
  Stream<KbNotificationEvent> get notifications;

  Future<KbListResult> listKbs({KbListParams params = const KbListParams()});

  Future<KbTreeResult> tree(KbTreeParams params);

  Future<KbSubscribeResult> subscribe(KbSubscribeParams params);

  Future<KbUnsubscribeResult> unsubscribe(KbUnsubscribeParams params);

  Future<KbNoteReadResult> readNote(KbNoteReadParams params);

  Future<KbCaptureResult> capture(KbCaptureParams params);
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

  Future<KbGraphResult> localGraph(KbGraphLocalParams params);

  Future<KbGraphResult> globalGraph(KbGraphGlobalParams params);

  Future<KbTypeListResult> listTypes(KbTypeListParams params);

  Future<KbTypeUpsertResult> upsertType(KbTypeUpsertParams params);

  Future<KbTypeDeleteResult> deleteType(KbTypeDeleteParams params);

  Future<KbViewListResult> listViews(KbViewListParams params);

  Future<KbViewQueryResult> queryView(KbViewQueryParams params);
  Future<KbBoardPage> boardPage(KbBoardPageParams params);

  Future<KbViewUpsertResult> upsertView(KbViewUpsertParams params);

  Future<KbViewDeleteResult> deleteView(KbViewDeleteParams params);

  Future<KbTemplateListResult> listTemplates(KbTemplateListParams params);

  Future<KbTemplateApplyResult> applyTemplate(KbTemplateApplyParams params);

  Future<KbDailyOpenResult> openDaily(KbDailyOpenParams params);

  Future<KbTaskListResult> listTasks(KbTaskListParams params);

  Future<KbTaskSetCheckedResult> setTaskChecked(KbTaskSetCheckedParams params);
  Future<KbTaskSetCheckedResult> setTaskDue(KbTaskSetDueParams params);

  Future<KbBookmarksListResult> listBookmarks(KbBookmarksListParams params);

  Future<KbBookmarksSetResult> setBookmarks(KbBookmarksSetParams params);

  Future<KbAssetUploadChunkResult> uploadAssetChunk(
    KbAssetUploadChunkParams params,
  );

  Future<KbAssetReadChunkResult> readAssetChunk(KbAssetReadChunkParams params);

  Future<KbAskModel> askStatus();
  Future<KbAskPreview> askPrepare(KbAskPrepareParams params);
  Future<KbAskResult> askAnswer(KbAskAnswerParams params);
  Future<KbAskOpenResult> askOpen(KbAskOpenParams params);
  Future<KbAskReleaseResult> askRelease(KbAskReleaseParams params);

  Future<KbManualTargetsResult> manualTargets(KbManualTargetsParams params);
  Future<KbManualOutline> manualOutline(KbManualOutlineParams params);
  Future<KbManualReview> manualReview(KbManualReviewParams params);
  Future<KbManualCommitResult> manualCommit(KbManualCommitParams params);
  Future<KbManualReview> manualRevert(KbManualRevertParams params);
  Future<KbManualReleaseResult> manualRelease(KbManualKey params);
  Future<KbManualRefineResult> manualRefine(KbManualRefineParams params);
  Future<KbReviewResult> reviewList(KbReviewListParams params);
  Future<KbReviewResult> reviewVerify(KbReviewVerifyParams params);
  Future<KbReviewResult> reviewRemove(KbReviewRemoveParams params);
  Future<KbReviewResult> reviewCase(KbReviewCaseParams params);
  Future<KbReviewFilesResult> reviewFiles(KbReviewFilesParams params);

  Future<KbDistillPreviewResult> distillPreview(KbDistillPreviewParams params);

  Future<KbDistillCommitResult> distillCommit(KbDistillCommitParams params);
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

  static void assertMobileMethodAllowed(String method) {
    if (_desktopOnlySet.contains(method) ||
        !_mobileAllowedSet.contains(method)) {
      throw StateError(
        'Mobile KB security violation: forbidden RPC method "$method".',
      );
    }
  }

  void _assertMobileAllowed(String method) => assertMobileMethodAllowed(method);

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
      supportsTurnRefs: res.supportsTurnRefs,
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
  Future<KbCaptureResult> capture(KbCaptureParams params) => _invoke(
    RpcMethods.kbCapture,
    params: params.toJson(),
    fromJson: KbCaptureResult.fromJson,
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
  Future<KbGraphResult> localGraph(KbGraphLocalParams params) => _invoke(
    RpcMethods.kbGraphLocal,
    params: params.toJson(),
    fromJson: KbGraphResult.fromJson,
  );

  @override
  Future<KbGraphResult> globalGraph(KbGraphGlobalParams params) => _invoke(
    RpcMethods.kbGraphGlobal,
    params: params.toJson(),
    fromJson: KbGraphResult.fromJson,
  );

  @override
  Future<KbTypeListResult> listTypes(KbTypeListParams params) => _invoke(
    RpcMethods.kbTypeList,
    params: params.toJson(),
    fromJson: KbTypeListResult.fromJson,
  );

  @override
  Future<KbTypeUpsertResult> upsertType(KbTypeUpsertParams params) => _invoke(
    RpcMethods.kbTypeUpsert,
    params: params.toJson(),
    fromJson: KbTypeUpsertResult.fromJson,
  );

  @override
  Future<KbTypeDeleteResult> deleteType(KbTypeDeleteParams params) => _invoke(
    RpcMethods.kbTypeDelete,
    params: params.toJson(),
    fromJson: KbTypeDeleteResult.fromJson,
  );

  @override
  Future<KbViewListResult> listViews(KbViewListParams params) => _invoke(
    RpcMethods.kbViewList,
    params: params.toJson(),
    fromJson: KbViewListResult.fromJson,
  );

  @override
  Future<KbBoardPage> boardPage(KbBoardPageParams params) => _invoke(
    RpcMethods.kbBoardPage,
    params: params.toJson(),
    fromJson: KbBoardPage.fromJson,
  );

  @override
  Future<KbViewQueryResult> queryView(KbViewQueryParams params) => _invoke(
    RpcMethods.kbViewQuery,
    params: params.toJson(),
    fromJson: KbViewQueryResult.fromJson,
  );

  @override
  Future<KbViewUpsertResult> upsertView(KbViewUpsertParams params) => _invoke(
    RpcMethods.kbViewUpsert,
    params: params.toJson(),
    fromJson: KbViewUpsertResult.fromJson,
  );

  @override
  Future<KbViewDeleteResult> deleteView(KbViewDeleteParams params) => _invoke(
    RpcMethods.kbViewDelete,
    params: params.toJson(),
    fromJson: KbViewDeleteResult.fromJson,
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
  Future<KbTaskListResult> listTasks(KbTaskListParams params) => _invoke(
    RpcMethods.kbTaskList,
    params: params.toJson(),
    fromJson: KbTaskListResult.fromJson,
  );

  @override
  Future<KbTaskSetCheckedResult> setTaskDue(KbTaskSetDueParams params) =>
      _invoke(
        RpcMethods.kbTaskSetDue,
        params: params.toJson(),
        fromJson: KbTaskSetCheckedResult.fromJson,
      );

  @override
  Future<KbTaskSetCheckedResult> setTaskChecked(
    KbTaskSetCheckedParams params,
  ) => _invoke(
    RpcMethods.kbTaskSetChecked,
    params: params.toJson(),
    fromJson: KbTaskSetCheckedResult.fromJson,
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

  @override
  Future<KbAskModel> askStatus() =>
      _invoke(RpcMethods.kbAskStatus, fromJson: KbAskModel.fromJson);
  @override
  Future<KbAskPreview> askPrepare(KbAskPrepareParams params) => _invoke(
    RpcMethods.kbAskPrepare,
    params: params.toJson(),
    fromJson: KbAskPreview.fromJson,
  );
  @override
  Future<KbAskResult> askAnswer(KbAskAnswerParams params) => _invoke(
    RpcMethods.kbAskAnswer,
    params: params.toJson(),
    fromJson: KbAskResult.fromJson,
  );
  @override
  Future<KbAskOpenResult> askOpen(KbAskOpenParams params) => _invoke(
    RpcMethods.kbAskOpen,
    params: params.toJson(),
    fromJson: KbAskOpenResult.fromJson,
  );
  @override
  Future<KbAskReleaseResult> askRelease(KbAskReleaseParams params) => _invoke(
    RpcMethods.kbAskRelease,
    params: params.toJson(),
    fromJson: KbAskReleaseResult.fromJson,
  );

  @override
  Future<KbManualTargetsResult> manualTargets(KbManualTargetsParams params) =>
      _invoke(
        RpcMethods.kbManualTargets,
        params: params.toJson(),
        fromJson: KbManualTargetsResult.fromJson,
      );

  @override
  Future<KbManualOutline> manualOutline(KbManualOutlineParams params) =>
      _invoke(
        RpcMethods.kbManualOutline,
        params: params.toJson(),
        fromJson: KbManualOutline.fromJson,
      );

  @override
  Future<KbManualReview> manualReview(KbManualReviewParams params) => _invoke(
    RpcMethods.kbManualReview,
    params: params.toJson(),
    fromJson: KbManualReview.fromJson,
  );

  @override
  Future<KbManualCommitResult> manualCommit(KbManualCommitParams params) =>
      _invoke(
        RpcMethods.kbManualCommit,
        params: params.toJson(),
        fromJson: KbManualCommitResult.fromJson,
      );

  @override
  Future<KbManualReview> manualRevert(KbManualRevertParams params) => _invoke(
    RpcMethods.kbManualRevert,
    params: params.toJson(),
    fromJson: KbManualReview.fromJson,
  );

  @override
  Future<KbManualReleaseResult> manualRelease(KbManualKey params) => _invoke(
    RpcMethods.kbManualRelease,
    params: params.toJson(),
    fromJson: KbManualReleaseResult.fromJson,
  );

  @override
  Future<KbManualRefineResult> manualRefine(KbManualRefineParams params) =>
      _invoke(
        RpcMethods.kbManualRefine,
        params: params.toJson(),
        fromJson: KbManualRefineResult.fromJson,
      );

  @override
  Future<KbReviewResult> reviewList(KbReviewListParams params) => _invoke(
    RpcMethods.kbReviewList,
    params: params.toJson(),
    fromJson: KbReviewResult.fromJson,
  );

  @override
  Future<KbReviewResult> reviewVerify(KbReviewVerifyParams params) => _invoke(
    RpcMethods.kbReviewVerify,
    params: params.toJson(),
    fromJson: KbReviewResult.fromJson,
  );

  @override
  Future<KbReviewResult> reviewRemove(KbReviewRemoveParams params) => _invoke(
    RpcMethods.kbReviewRemove,
    params: params.toJson(),
    fromJson: KbReviewResult.fromJson,
  );

  @override
  Future<KbReviewResult> reviewCase(KbReviewCaseParams params) => _invoke(
    RpcMethods.kbReviewCase,
    params: params.toJson(),
    fromJson: KbReviewResult.fromJson,
  );

  @override
  Future<KbReviewFilesResult> reviewFiles(KbReviewFilesParams params) =>
      _invoke(
        RpcMethods.kbReviewFiles,
        params: params.toJson(),
        fromJson: KbReviewFilesResult.fromJson,
      );

  @override
  Future<KbDistillPreviewResult> distillPreview(
    KbDistillPreviewParams params,
  ) => _invoke(
    RpcMethods.kbDistillPreview,
    params: params.toJson(),
    fromJson: KbDistillPreviewResult.fromJson,
  );

  @override
  Future<KbDistillCommitResult> distillCommit(KbDistillCommitParams params) =>
      _invoke(
        RpcMethods.kbDistillCommit,
        params: params.toJson(),
        fromJson: KbDistillCommitResult.fromJson,
      );
}

/// Strips `rootPath` defensively so Mobile UI and caches can never see or leak
/// host absolute filesystem paths.
KbSummary sanitizeKbSummaryForMobile(KbSummary kb) {
  if (kb.rootPath == null && kb.manifest == null) {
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
    reviewCounts: kb.reviewCounts,
    name: kb.name,
    noteCount: kb.noteCount,
    rootPath: null,
    inboxDir: kb.inboxDir,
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

/// Category of a structured `@` Knowledge Base mention chip attached to a
/// Thread composer prompt (`@kb:`, `@note:`, `@folder:`, `@tag:`, `@type:`).
enum KbMentionKind { kb, note, folder, tag, type }

/// Structured Knowledge Base reference chip attached to a Thread prompt or
/// staged via「发送到会话」from the Mobile KB Editor.
final class KbMentionRef {
  const KbMentionRef({
    required this.kind,
    required this.kbId,
    required this.value,
    required this.label,
    this.hostId,
    this.kbName,
    this.noteKey,
    this.anchor,
    this.preview,
    this.contentSha256,
  });

  factory KbMentionRef.kb({required KbId kbId, required String name}) =>
      KbMentionRef(
        kind: KbMentionKind.kb,
        kbId: kbId,
        value: kbId,
        label: name,
      );

  factory KbMentionRef.note({
    required KbId kbId,
    required String relPath,
    String? label,
    String? anchor,
    String? preview,
    String? noteKey,
    String? contentSha256,
  }) => KbMentionRef(
    noteKey: noteKey,
    contentSha256: contentSha256,
    kind: KbMentionKind.note,
    anchor: anchor,
    preview: preview,
    kbId: kbId,
    value: relPath,
    label: label ?? kbFilenameStem(relPath),
  );

  factory KbMentionRef.folder({
    required KbId kbId,
    required String folderPath,
  }) => KbMentionRef(
    kind: KbMentionKind.folder,
    kbId: kbId,
    value: folderPath,
    label: folderPath,
  );

  factory KbMentionRef.tag({required KbId kbId, required String tag}) {
    final clean = tag.startsWith('#') ? tag.substring(1) : tag;
    return KbMentionRef(
      kind: KbMentionKind.tag,
      kbId: kbId,
      value: clean,
      label: '#$clean',
    );
  }

  factory KbMentionRef.type({
    required KbId kbId,
    required String slug,
    String? name,
  }) => KbMentionRef(
    kind: KbMentionKind.type,
    kbId: kbId,
    value: slug,
    label: name ?? slug,
  );

  final KbMentionKind kind;
  final KbId kbId;
  final String value;
  final String label;
  final HostId? hostId;
  final String? kbName;
  final String? noteKey;
  final String? anchor;
  final String? preview;
  final String? contentSha256;

  KbMentionRef inLibrary(KbSummary kb) {
    if (kb.id != kbId || (hostId != null && hostId != kb.hostId)) {
      throw ArgumentError('引用和知识库来源不一致');
    }
    return KbMentionRef(
      kind: kind,
      kbId: kbId,
      value: value,
      label: label,
      hostId: kb.hostId,
      kbName: kb.name,
      noteKey: noteKey,
      anchor: anchor,
      preview: preview,
      contentSha256: contentSha256,
    );
  }

  KbTurnRef toWire() => KbTurnRef(
    hostId: hostId!,
    kbId: kbId,
    kind: KbReferenceKind.fromJson(kind.name),
    value: value,
    noteKey: noteKey,
    contentSha256: contentSha256,
    anchor: anchor,
  );

  String get location => kbName == null ? token : '$kbName · $value';

  /// Canonical structured prefix token embedded in outgoing prompts so the
  /// host prompt assembler (`parse_kb_prompt_mentions`) can resolve the
  /// referenced KB entity precisely, quoting values containing whitespace or
  /// trailing punctuation.
  String get token {
    final prefix = switch (kind) {
      KbMentionKind.kb => 'kb',
      KbMentionKind.note => 'note',
      KbMentionKind.folder => 'folder',
      KbMentionKind.tag => 'tag',
      KbMentionKind.type => 'type',
    };
    final needsQuotes = RegExp(r'''[\s,;)\]}!?。，；、）】'"]''').hasMatch(value);
    if (!needsQuotes) {
      return '@$prefix:$value';
    }
    if (!value.contains('"')) {
      return '@$prefix:"$value"';
    }
    if (!value.contains("'")) {
      return "@$prefix:'$value'";
    }
    final sanitized = value.replaceAll('"', '');
    return '@$prefix:"$sanitized"';
  }

  String get chipLabel {
    final prefix = switch (kind) {
      KbMentionKind.kb => '@kb:',
      KbMentionKind.note => '@note:',
      KbMentionKind.folder => '@folder:',
      KbMentionKind.tag => '@tag:',
      KbMentionKind.type => '@type:',
    };
    final name = anchor == null ? label : '${kbFilenameStem(value)} · $label';
    return kbName != null && kind != KbMentionKind.kb
        ? '$kbName · $prefix$name'
        : '$prefix$name';
  }

  String get uniqueKey =>
      '$hostId::$kbId::${kind.name}::$value::${anchor ?? ''}';

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is KbMentionRef &&
          kind == other.kind &&
          hostId == other.hostId &&
          kbId == other.kbId &&
          value == other.value &&
          anchor == other.anchor;

  @override
  int get hashCode => Object.hash(hostId, kind, kbId, value, anchor);
}

/// Formats staged [mentions] together with the user's [prompt] so structured
/// `@kb:` / `@note:` / `@folder:` / `@tag:` / `@type:` hints reach the host.
String composePromptWithKbMentions(String prompt, List<KbMentionRef> mentions) {
  final trimmed = prompt.trim();
  if (mentions.isEmpty) {
    return trimmed;
  }
  final tokens = mentions.map((m) => m.token).join(' ');
  if (trimmed.isEmpty) {
    return tokens;
  }
  return '$tokens\n$trimmed';
}

/// Caption for the transcript. The agent uses only the separately encoded
/// bindings. Do not parse this text to reconstruct selected notes.
String kbTurnCaption(String text, List<KbMentionRef> mentions) {
  if (mentions.isEmpty) return text.trim();
  final labels = mentions.map((m) => m.location).join('，');
  return '[知识库引用: $labels] 请使用内置知识库工具按需读取上述引用内容。\n${text.trim()}'.trimRight();
}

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
  KbOpenTab({
    Object? editorSession,
    required this.kbId,
    required this.relPath,
    required this.note,
    String? workingRawContent,
    markdown.MarkdownSnapshot? snapshot,
    required this.workingProperties,
    this.pendingProperties = const {},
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
  }) : assert((snapshot == null) != (workingRawContent == null)),
       _body =
           snapshot ?? markdown.MarkdownSnapshot.fromText(workingRawContent!),
       editorSession = editorSession ?? Object();

  /// 同一标签改名、保存或移动后继续使用原编辑会话，关闭再打开时重新创建。
  final Object editorSession;
  final KbId kbId;
  final String relPath;
  final KbNoteDetail note;
  final markdown.MarkdownSnapshot _body;
  String get workingRawContent => _body.text;
  final Map<String, Object?> workingProperties;

  /// Only values not yet acknowledged by the host. Null means remove a key.
  final Map<String, Object?> pendingProperties;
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
    markdown.MarkdownSnapshot? snapshot,
    Map<String, Object?>? workingProperties,
    Map<String, Object?>? pendingProperties,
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
      editorSession: editorSession,
      kbId: kbId,
      relPath: relPath ?? this.relPath,
      note: note ?? this.note,
      snapshot:
          snapshot ??
          (workingRawContent == null
              ? _body
              : markdown.MarkdownSnapshot.fromText(workingRawContent)),
      workingProperties: workingProperties ?? this.workingProperties,
      pendingProperties: pendingProperties ?? this.pendingProperties,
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
List<KbOutlineHeading> extractKbOutline(String rawMarkdown) =>
    kbOutlineFromDocument(markdown.DocumentBuffer.fromMarkdown(rawMarkdown));

/// Use the editor's real block boundaries. A table, quote or fenced section
/// can span many source lines while occupying exactly one viewport item.
List<KbOutlineHeading> kbOutlineFromDocument(markdown.DocumentBuffer doc) {
  var line = doc.frontmatter?.lineCount ?? 0;
  final headings = <KbOutlineHeading>[];
  for (var i = 0; i < doc.blockCount; i++) {
    final block = doc.blockAt(i);
    if (block.kind == markdown.BlockKind.heading) {
      final title = block.source
          .substring(block.metadata.prefixEndUtf16)
          .trim()
          .replaceFirst(RegExp(r'\s+\^[\w-]+$'), '')
          .replaceFirst(RegExp(r'\s+#+$'), '');
      headings.add(
        KbOutlineHeading(
          level: block.metadata.headingLevel,
          title: title.isEmpty ? '未命名章节' : title,
          lineIndex: line,
          blockIndex: i,
        ),
      );
    }
    line++;
    if (block.source.contains('\n')) {
      line += '\n'.allMatches(block.source).length;
    }
  }
  return headings;
}

/// Adjacent sibling including its descendants. Never cross a parent boundary.
int? kbOutlineSibling(List<KbOutlineHeading> outline, int from, int direction) {
  if (from < 0 || from >= outline.length || direction.abs() != 1) return null;
  final level = outline[from].level;
  for (var i = from + direction; i >= 0 && i < outline.length; i += direction) {
    if (outline[i].level == level) return i;
    if (outline[i].level < level) return null;
  }
  return null;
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
    this._panelVersion,
    this.hostId,
    this.isOnline = false,
    this.syncingDrafts = false,
    this.kbs = const <KbSummary>[],
    this.activeKbId,
    this.isLoadingKbs = false,
    this.isLoadingTree = false,
    this.treeNodes = const <KbTreeNode>[],
    this.totalNotes = 0,
    this.noteTypes = const <KbNoteType>[],
    this.dataViews = const <KbDataView>[],
    this.templates = const <KbTemplateSummary>[],
    this.bookmarks = const <KbBookmarkItem>[],
    this.trashItems = const <KbTrashItem>[],
    this.isLoadingTrash = false,
    this.tagCounts = const <String, int>{},
    this.searchQueryText = '',
    this.searchFolderPrefix,
    this.searchTagFilter,
    this.searchTypeFilter,
    this.searchProperty,
    this.searchRelated = false,
    this.searchHits = const <KbSearchHit>[],
    this.isSearching = false,
    this.nextSearchCursor,
    this.searchTotalCount = 0,
    this.openTabs = const <KbOpenTab>[],
    this.activeTabKey,
    this.backlinks = const <KbBacklinkItem>[],
    this.outlinks = const <KbOutlinkItem>[],
    this.isLoadingLinks = false,
    this.localGraph,
    this.localGraphDepth = 1,
    this.isLoadingLocalGraph = false,
    this.globalGraph,
    this.isLoadingGlobalGraph = false,
    this.stagedThreadMentions = const <KbMentionRef>[],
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

  // A marker for the surrounding panels, never a snapshot of the text.
  // Only consecutive, body-only edits can share one marker.
  final Object? _panelVersion;
  final HostId? hostId;
  final bool isOnline;
  final bool syncingDrafts;
  final List<KbSummary> kbs;
  final KbId? activeKbId;
  final bool isLoadingKbs;
  final bool isLoadingTree;
  final List<KbTreeNode> treeNodes;
  final int totalNotes;
  final List<KbNoteType> noteTypes;
  final List<KbDataView> dataViews;
  final List<KbTemplateSummary> templates;
  final List<KbBookmarkItem> bookmarks;
  final List<KbTrashItem> trashItems;
  final bool isLoadingTrash;
  final Map<String, int> tagCounts;
  final String searchQueryText;
  final String? searchFolderPrefix;
  final String? searchTagFilter;
  final String? searchTypeFilter;
  final KbSearchProperty? searchProperty;
  final bool searchRelated;
  final List<KbSearchHit> searchHits;
  final bool isSearching;
  final String? nextSearchCursor;
  final int searchTotalCount;
  final List<KbOpenTab> openTabs;
  final String? activeTabKey;
  final List<KbBacklinkItem> backlinks;
  final List<KbOutlinkItem> outlinks;
  final bool isLoadingLinks;
  final KbGraphResult? localGraph;
  final int localGraphDepth;
  final bool isLoadingLocalGraph;
  final KbGraphResult? globalGraph;
  final bool isLoadingGlobalGraph;
  final List<KbMentionRef> stagedThreadMentions;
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

  /// Browsing a library as a paired user and attaching it to an Agent
  /// conversation have different scopes. Check the destination each time.
  bool canMention(KbId id, HostId? destinationHost, ProjectId? project) {
    if (destinationHost == null || hostId != destinationHost) return false;
    return kbs.any(
      (kb) =>
          kb.id == id &&
          kb.hostId == destinationHost &&
          (kb.globalEnabled ||
              (project != null &&
                  project.isNotEmpty &&
                  kb.mountedProjects.any(
                    (mount) => mount.projectId == project,
                  ))),
    );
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
          final insert = display == stem ? '[[$stem]] ' : '[[$stem|$display]] ';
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
    bool bodyOnly = false,
    HostId? hostId,
    bool clearHostId = false,
    bool? isOnline,
    bool? syncingDrafts,
    List<KbSummary>? kbs,
    KbId? activeKbId,
    bool clearActiveKbId = false,
    bool? isLoadingKbs,
    bool? isLoadingTree,
    List<KbTreeNode>? treeNodes,
    int? totalNotes,
    List<KbNoteType>? noteTypes,
    List<KbDataView>? dataViews,
    List<KbTemplateSummary>? templates,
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
    KbSearchProperty? searchProperty,
    bool clearSearchProperty = false,
    bool? searchRelated,
    List<KbSearchHit>? searchHits,
    bool? isSearching,
    String? nextSearchCursor,
    bool clearSearchCursor = false,
    int? searchTotalCount,
    List<KbOpenTab>? openTabs,
    String? activeTabKey,
    bool clearActiveTabKey = false,
    List<KbBacklinkItem>? backlinks,
    List<KbOutlinkItem>? outlinks,
    bool? isLoadingLinks,
    KbGraphResult? localGraph,
    bool clearLocalGraph = false,
    int? localGraphDepth,
    bool? isLoadingLocalGraph,
    KbGraphResult? globalGraph,
    bool clearGlobalGraph = false,
    bool? isLoadingGlobalGraph,
    List<KbMentionRef>? stagedThreadMentions,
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
      panelVersion: bodyOnly ? (_panelVersion ?? Object()) : Object(),
      hostId: clearHostId ? null : (hostId ?? this.hostId),
      isOnline: isOnline ?? this.isOnline,
      syncingDrafts: syncingDrafts ?? this.syncingDrafts,
      kbs: kbs ?? this.kbs,
      activeKbId: clearActiveKbId ? null : (activeKbId ?? this.activeKbId),
      isLoadingKbs: isLoadingKbs ?? this.isLoadingKbs,
      isLoadingTree: isLoadingTree ?? this.isLoadingTree,
      treeNodes: treeNodes ?? this.treeNodes,
      totalNotes: totalNotes ?? this.totalNotes,
      noteTypes: noteTypes ?? this.noteTypes,
      dataViews: dataViews ?? this.dataViews,
      templates: templates ?? this.templates,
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
      searchProperty: clearSearchProperty
          ? null
          : searchProperty ?? this.searchProperty,
      searchRelated: searchRelated ?? this.searchRelated,
      searchHits: searchHits ?? this.searchHits,
      isSearching: isSearching ?? this.isSearching,
      nextSearchCursor: clearSearchCursor
          ? null
          : nextSearchCursor ?? this.nextSearchCursor,
      searchTotalCount: searchTotalCount ?? this.searchTotalCount,
      openTabs: openTabs ?? this.openTabs,
      activeTabKey: clearActiveTabKey
          ? null
          : (activeTabKey ?? this.activeTabKey),
      backlinks: backlinks ?? this.backlinks,
      outlinks: outlinks ?? this.outlinks,
      isLoadingLinks: isLoadingLinks ?? this.isLoadingLinks,
      localGraph: clearLocalGraph ? null : (localGraph ?? this.localGraph),
      localGraphDepth: localGraphDepth ?? this.localGraphDepth,
      isLoadingLocalGraph: isLoadingLocalGraph ?? this.isLoadingLocalGraph,
      globalGraph: clearGlobalGraph ? null : (globalGraph ?? this.globalGraph),
      isLoadingGlobalGraph: isLoadingGlobalGraph ?? this.isLoadingGlobalGraph,
      stagedThreadMentions: stagedThreadMentions ?? this.stagedThreadMentions,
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
final kbPersonalProvider = ChangeNotifierProvider<KbPersonalStore>(
  (ref) => KbPersonalStore(
    store: ref.watch(kbLocalStoreProvider),
    credentials: ref.watch(secureStoreProvider),
    uuid: ref.watch(uuidGeneratorProvider),
  ),
);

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
  int _searchGeneration = 0;
  int _bookmarksGeneration = 0;
  int _libraryGeneration = 0;
  int _tagGeneration = 0;
  Future<void>? _subscriptionTail;
  final Set<String> _fileOperations = {};
  KbState get _libraryState => state;
  final _editorTarget = Expando<int>('kb-source-block');

  int? takeTargetBlock(KbOpenTab tab) {
    final index = _editorTarget[tab.editorSession];
    _editorTarget[tab.editorSession] = null;
    return index;
  }

  void revealSourceBlock(KbOpenTab tab, int index) {
    if (!_sameEditor(tab) || state.activeTabKey != tab.key) return;
    _editorTarget[tab.editorSession] = index;
    state = state.copyWith(activeTabKey: tab.key);
  }

  KbId? _subscribedKbId;
  bool _disposed = false;
  Future<void>? _flushingDrafts;
  Future<void>? _savingDisconnectedTabs;
  final Map<String, Timer> _autosaveTimers = <String, Timer>{};
  // A manual save, a property edit, and closing a tab can all race the timer.
  // Read the next base revision only after the previous write has settled.
  final Map<String, Future<bool>> _saveTails = {};
  // A slow disk needs at most one follow-up write for each open editor. It
  // reads the newest snapshot when it reaches the front of the save queue.
  final _queuedOfflineEdits = <Object>{};

  final Set<String> _inFlightOwnWrites = <String>{};
  final Map<String, int> _lastOwnWrittenRevision = <String, int>{};

  void _recordOwnWrittenRevision(String tabKey, int revision) {
    final prev = _lastOwnWrittenRevision[tabKey];
    if (prev == null || revision > prev) {
      _lastOwnWrittenRevision[tabKey] = revision;
    }
  }

  KbAssetLruCache get assetCache => ref.read(kbAssetCacheProvider);
  KbOfflineCache get offlineCache => ref
      .read(kbOfflineCacheProvider)
      .forHost(state.hostId ?? state.kbs.firstOrNull?.hostId);

  bool _currentClient(KbRpcClient? client) =>
      !_disposed && identical(client, _activeClient);

  bool _sameEditor(KbOpenTab before) {
    final now = _tabByKey(before.key);
    return now != null &&
        identical(before.editorSession, now.editorSession) &&
        before.workingRawContent == now.workingRawContent &&
        before.isDirty == now.isDirty &&
        before.baseRevision == now.baseRevision &&
        identical(before.pendingProperties, now.pendingProperties);
  }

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
      final switching = previous?.activeHostId != next.activeHostId;
      if (switching || (!next.isReady && _boundSessionId != 0)) {
        _cancelAllAutosaveTimers();
        _preserveDisconnectedTabs();
      }
      if (switching) {
        unawaited(_detachClient());
        final nextCache = ref
            .read(kbOfflineCacheProvider)
            .forHost(next.activeHostId);
        state = KbState(
          hostId: next.activeHostId,
          isOnline: next.isReady,
          pendingDrafts: nextCache.pendingDrafts,
          conflictCopyNotices: nextCache.conflictCopies,
          cachedNoteCount: nextCache.cachedNoteCount,
          assetCacheBytes: assetCache.totalBytes,
        );
        unawaited(_hydrateOfflineForHost(next.activeHostId));
      }
      if (next.isReady && next.rpcSessionId != _boundSessionId) {
        unawaited(_attachFromConnection(next));
      } else if (!next.isReady && _boundSessionId != 0) {
        unawaited(_detachClient());
        if (!_disposed) {
          state = state.copyWith(
            isOnline: false,
            syncingDrafts: false,
            isSearching: false,
            clearSearchCursor: true,
          );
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

  // Snapshot before clearing the previous host. In particular, a disconnect
  // may arrive during the 500 ms debounce or while an update is in flight.
  void _preserveDisconnectedTabs() {
    final dirty = state.openTabs.where((tab) => tab.isDirty).toList();
    if (dirty.isEmpty) return;
    final previous = _savingDisconnectedTabs;
    final pending = Future.wait<void>([
      ?previous,
      for (final tab in dirty)
        _enqueueTabAsOfflineDraft(tab).catchError((Object error) {
          if (_disposed || !_sameEditor(tab)) return;
          final current = _tabByKey(tab.key);
          if (current != null &&
              current.workingRawContent == tab.workingRawContent) {
            _upsertTab(
              current.copyWith(
                saveStatus: KbSaveStatus.error,
                saveError: '离线草稿保存失败，请检查存储空间后重试。',
              ),
              activate: false,
            );
          }
        }),
    ]).then<void>((_) {});
    _savingDisconnectedTabs = pending;
    unawaited(
      pending.whenComplete(() {
        if (identical(_savingDisconnectedTabs, pending)) {
          _savingDisconnectedTabs = null;
        }
      }),
    );
  }

  Future<void> _hydrateCaches() async {
    await offlineCache.hydrate();
    await assetCache.hydrate();
    if (!_disposed) {
      state = state.copyWith(
        pendingDrafts: offlineCache.pendingDrafts,
        conflictCopyNotices: offlineCache.conflictCopies,
        cachedNoteCount: offlineCache.cachedNoteCount,
        assetCacheBytes: assetCache.totalBytes,
      );
    }
  }

  Future<void> _hydrateOfflineForHost(HostId? hostId) async {
    await _hydrateCaches();
    if (_disposed ||
        hostId == null ||
        hostId != state.hostId ||
        _activeClient != null) {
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
      ++_attachGeneration;
      _boundSessionId = 0;
    }
    final wrapper = _ownedRpcWrapper;
    _ownedRpcWrapper = null;
    _activeClient = null;
    ++_searchGeneration;
    ++_bookmarksGeneration;
    ++_libraryGeneration;
    _subscriptionTail = null;
    _fileOperations.clear();
    _flushingDrafts = null;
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
    if (wrapper != null) {
      await wrapper.dispose();
    }
  }

  Future<void> _onConnected() async {
    // Pending requests carry their original host, library, revision and hash.
    // A slow directory or tag scan must not keep them waiting on reconnect.
    if (_disposed) return;
    await Future.wait<void>([flushPendingDrafts(), refreshKbs()]);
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
      if (!_currentClient(client)) {
        return;
      }
      final sanitized = res.kbs
          .map(sanitizeKbSummaryForMobile)
          .toList(growable: false);
      if (hostId != null) {
        await offlineCache.cacheKbsForHost(hostId, sanitized);
        if (!_currentClient(client)) return;
      }
      KbId? nextActive = state.activeKbId;
      if (nextActive == null || !sanitized.any((k) => k.id == nextActive)) {
        nextActive = sanitized.isNotEmpty ? sanitized.first.id : null;
      }
      if (state.activeKbId != nextActive) clearSearch();
      state = state.copyWith(
        kbs: List<KbSummary>.unmodifiable(sanitized),
        bookmarks: state.activeKbId == nextActive ? null : const [],
        activeKbId: nextActive,
        clearActiveKbId: nextActive == null,
        isLoadingKbs: false,
        clearErrorMessage: true,
      );
      if (nextActive != null) {
        await selectKb(nextActive, forceReload: true);
      }
    } catch (err) {
      if (!_currentClient(client)) return;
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
        _subscriptionTail == null &&
        state.treeNodes.isNotEmpty) {
      return;
    }
    final client = _activeClient;
    final generation = ++_libraryGeneration;
    bool current() =>
        !_disposed &&
        identical(client, _activeClient) &&
        generation == _libraryGeneration;
    if (!_disposed) {
      final changed = state.activeKbId != kbId;
      if (changed) clearSearch();
      state = state.copyWith(
        bookmarks: changed ? const [] : null,
        treeNodes: changed ? const [] : null,
        totalNotes: changed ? 0 : null,
        noteTypes: changed ? const [] : null,
        dataViews: changed ? const [] : null,
        templates: changed ? const [] : null,
        trashItems: changed ? const [] : null,
        tagCounts: changed ? const {} : null,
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

    // A→B→A can occur before the first unsubscribe completes. Serialize
    // changes to the host subscription and only hydrate the latest selection.
    final predecessor = _subscriptionTail;
    Future<void> subscribe() async {
      await predecessor;
      if (!current()) return;
      final from = _subscribedKbId;
      if (from == kbId) return;
      if (from != null) {
        try {
          await client.unsubscribe(KbUnsubscribeParams(kbId: from));
        } catch (_) {}
        if (!identical(client, _activeClient)) return;
        _subscribedKbId = null;
      }
      if (!current()) return;
      try {
        await client.subscribe(KbSubscribeParams(kbId: kbId));
        if (identical(client, _activeClient)) _subscribedKbId = kbId;
      } catch (_) {}
    }

    final transition = subscribe();
    _subscriptionTail = transition;
    await transition;
    if (identical(transition, _subscriptionTail)) _subscriptionTail = null;
    if (!current()) return;

    await Future.wait<void>(<Future<void>>[
      refreshTree(kbId: kbId),
      _loadTypesBestEffort(kbId),
      loadViews(kbId: kbId),
      loadTemplates(kbId: kbId),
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
      if (!_currentClient(client)) return;
      await offlineCache.cacheTreeForKb(targetKbId, res.root);
      if (_currentClient(client) && state.activeKbId == targetKbId) {
        state = state.copyWith(
          treeNodes: List<KbTreeNode>.unmodifiable(res.root),
          totalNotes: res.totalNotes,
          isLoadingTree: false,
          clearErrorMessage: true,
        );
      }
    } catch (err) {
      if (!_currentClient(client)) return;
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
      if (!_currentClient(client)) return;
      if (!_disposed && state.activeKbId == kbId) {
        state = state.copyWith(
          noteTypes: List<KbNoteType>.unmodifiable(res.types),
        );
      }
    } catch (_) {}
  }

  Future<void> _refreshTagsBestEffort(KbId kbId) async {
    final client = _activeClient;
    if (client == null || state.activeKbId != kbId) return;
    final generation = ++_tagGeneration;
    final counts = <String, int>{};
    final paths = <String>{};
    final cursors = <String>{};
    String? cursor;
    try {
      do {
        final page = await client.search(
          KbSearchParams(
            kbId: kbId,
            query: KbSearchQuery(
              limit: 200,
              cursor: cursor,
              includeSnippets: false,
            ),
          ),
        );
        if (_disposed ||
            !identical(client, _activeClient) ||
            state.activeKbId != kbId ||
            generation != _tagGeneration) {
          return;
        }
        final previous = paths.length;
        for (final hit in page.hits) {
          if (hit.kbId != kbId || !paths.add(hit.note.relPath)) continue;
          final prefixes = <String>{};
          for (final tag in hit.note.tags) {
            final parts = tag
                .replaceFirst(RegExp('^#'), '')
                .split('/')
                .where((p) => p.isNotEmpty);
            var prefix = '';
            for (final part in parts) {
              prefix = prefix.isEmpty ? part : '$prefix/$part';
              prefixes.add(prefix);
            }
          }
          for (final tag in prefixes) {
            counts[tag] = (counts[tag] ?? 0) + 1;
          }
        }
        cursor = page.nextCursor;
        if (paths.length == previous) break;
      } while (cursor != null && cursors.add(cursor));
      state = state.copyWith(tagCounts: Map.unmodifiable(counts));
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
    KbSearchHit? fromSearch,
    KbNoteDetail? verifiedCitation,
  }) async {
    final generation = _attachGeneration;
    final requestedHost = state.hostId;
    final search = _searchGeneration;
    bool currentSearch() =>
        fromSearch == null ||
        (search == _searchGeneration &&
            fromSearch.kbId == state.activeKbId &&
            fromSearch.note.relPath == relPath &&
            requestedHost == state.hostId);
    await _hydrateCaches();
    if (_disposed ||
        !currentSearch() ||
        generation != _attachGeneration ||
        state.hostId != requestedHost) {
      return null;
    }
    final targetKbId = kbId ?? state.activeKbId;
    if (targetKbId == null) {
      return null;
    }

    final existing = state.findTab(targetKbId, relPath);
    if (activate && state.activeKbId != targetKbId) {
      unawaited(selectKb(targetKbId));
    }
    if (existing != null && existing.isDirty) {
      if (fromSearch?.passage != null) {
        reportError('此笔记有未保存的编辑，请保存后重新搜索。');
        return null;
      }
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
        // kb.ask.open returns one verified version and its location together.
        // Do not replace it with a later, unscoped read by path.
        detail =
            verifiedCitation ??
            (await client.readNote(
              KbNoteReadParams(kbId: targetKbId, relPath: relPath),
            )).note;
        if (!_currentClient(client) || !currentSearch()) return null;
        if (fromSearch?.passage != null &&
            (detail.summary.noteKey != fromSearch!.note.noteKey ||
                detail.contentSha256 != fromSearch.note.contentSha256)) {
          reportError('原文已更新，请重新搜索并核对段落。');
          return null;
        }
        await offlineCache.cacheNote(targetKbId, detail);
        if (!_currentClient(client) || !currentSearch()) return null;
      } catch (err) {
        if (!_currentClient(client) || !currentSearch()) return null;
        await _handleRpcFailure(err);
        if (_disposed || state.hostId != requestedHost) return null;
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

    if (_disposed || !currentSearch()) {
      return null;
    }

    final latest = state.findTab(targetKbId, relPath);
    if (!identical(latest, existing) &&
        (latest == null ||
            latest.isDirty ||
            latest.baseRevision >= detail.summary.revision ||
            !identical(latest.editorSession, existing?.editorSession))) {
      if (fromSearch?.passage != null) {
        reportError('笔记已在其他页面更新，请重新搜索并核对段落。');
        return null;
      }
      return latest;
    }
    final pending = offlineCache.getDraft(targetKbId, relPath);
    // A cached draft belongs to its own base. A fresh read must not silently
    // upgrade it to the new remote revision before its next save.
    final stale =
        pending != null &&
        (pending.baseRevision != detail.summary.revision ||
            pending.baseSha256 != null &&
                pending.baseSha256 != detail.contentSha256);
    final conflict = stale
        ? KbConflictDetail(
            kbId: targetKbId,
            noteKey: detail.summary.noteKey,
            relPath: relPath,
            expectedRevision: pending.baseRevision,
            currentRevision: detail.summary.revision,
            remoteNote: detail,
          )
        : null;
    final baseProps = _extractPropertiesMap(detail.properties);
    final workingRaw =
        pending?.rawContent ??
        (pending?.body != null
            ? '${_notePrefix(detail)}${pending!.body}'
            : detail.rawContent);
    final workingProps = {...baseProps, ...?pending?.properties}
      ..removeWhere((_, value) => value == null);
    final workingType =
        pending?.properties?.containsKey('type') == true &&
            pending!.properties!['type'] == null
        ? null
        : pending?.noteType ?? detail.summary.noteType;

    final nextTab = KbOpenTab(
      editorSession: existing?.editorSession,
      kbId: targetKbId,
      relPath: detail.summary.relPath,
      note: detail,
      workingRawContent: workingRaw,
      workingProperties: Map<String, Object?>.unmodifiable(workingProps),
      workingNoteType: workingType,
      pendingProperties: {
        ...?pending?.properties,
        if (pending?.noteType != null) 'type': pending!.noteType,
      },
      isDirty: pending != null,
      isOfflineCached: fromOfflineCache,
      activeConflict: conflict,
      saveStatus: stale
          ? KbSaveStatus.conflict
          : pending != null
          ? KbSaveStatus.offlineQueued
          : KbSaveStatus.saved,
      editorReloadVersion: (existing?.editorReloadVersion ?? 0) + 1,
    );

    if (fromSearch?.passage != null &&
        kbPassageBlock(nextTab, fromSearch!) == null) {
      reportError('原文已更新，请重新搜索并核对段落。');
      return null;
    }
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

  /// Prefer the host resolution, then a complete path, then a unique stem.
  /// Keep all ambiguous candidates so the editor can ask which path to open.
  List<String> wikilinkCandidates(String rawTarget) {
    final tab = state.activeTab;
    final kbId = tab?.kbId ?? state.activeKbId;
    final target = rawTarget.split('|').first.split('#').first.trim();
    if (kbId == null || target.isEmpty) return const [];
    for (final link in state.outlinks) {
      if (link.rawTarget == target && link.targetRelPath != null) {
        return [link.targetRelPath!];
      }
    }
    final stem = target
        .replaceFirst(RegExp(r'^\./'), '')
        .replaceFirst(RegExp(r'\.md$', caseSensitive: false), '');
    final lower = stem.toLowerCase();
    final exact = <String>{};
    final byName = <String>{};
    void walk(List<KbTreeNode> nodes) {
      for (final node in nodes) {
        if (node.kind == KbTreeNodeKind.note) {
          final path = node.relPath.toLowerCase().replaceFirst(
            RegExp(r'\.md$'),
            '',
          );
          if (path == lower || node.noteKey == target) {
            exact.add(node.relPath);
          } else if (!lower.contains('/') &&
              (path.split('/').last == lower ||
                  node.title?.toLowerCase() == lower)) {
            byName.add(node.relPath);
          }
        }
        if (node.children.isNotEmpty) walk(node.children);
      }
    }

    walk(
      kbId == state.activeKbId
          ? state.treeNodes
          : offlineCache.readCachedTreeForKb(kbId),
    );
    return (exact.isEmpty ? byName : exact).toList()..sort();
  }

  Future<KbOpenTab?> openWikilinkTarget(String rawTarget) async {
    final kbId = state.activeTab?.kbId ?? state.activeKbId;
    if (kbId == null) return null;
    final target = rawTarget.split('|').first.split('#').first.trim();
    if (target.isEmpty) return state.activeTab;
    final choices = wikilinkCandidates(rawTarget);
    if (choices.length > 1) {
      state = state.copyWith(errorMessage: '有多篇同名笔记，请按路径选择。');
      return null;
    }
    final path = choices.isEmpty
        ? (target.toLowerCase().endsWith('.md') ? target : '$target.md')
        : choices.single;
    return openNote(path, kbId: kbId);
  }

  /// Switches the focused tab without reloading clean state.
  void activateTab(String tabKey) {
    final tab = _tabByKey(tabKey);
    if (tab == null) return;
    if (state.activeKbId != tab.kbId) unawaited(selectKb(tab.kbId));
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

  /// Keep the editor open until its last edit is acknowledged or safely queued.
  Future<bool> closeTab(String tabKey) async {
    final tab = _tabByKey(tabKey);
    if (tab == null) return true;
    if (tab.isDirty || _saveTails.containsKey(tabKey)) {
      final host = state.hostId;
      if (tab.activeConflict == null) {
        await saveTabNow(tabKey);
      }
      if (_disposed || state.hostId != host) return false;
      final latest = _tabByKey(tabKey);
      if (latest == null) return true;
      final safelyQueued =
          latest.saveStatus == KbSaveStatus.offlineQueued &&
          offlineCache.getDraft(latest.kbId, latest.relPath)?.rawContent ==
              latest.workingRawContent;
      if (latest.activeConflict != null || (latest.isDirty && !safelyQueued)) {
        activateTab(tabKey);
        return false;
      }
    }
    _removeTab(tabKey);
    return true;
  }

  void _removeTab(String tabKey) {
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
    if (nextActive != null && nextActive != tabKey) {
      final next = _tabByKey(nextActive);
      if (next != null && state.activeKbId != next.kbId) {
        unawaited(selectKb(next.kbId));
      }
      if (_activeClient != null) unawaited(loadInspectorForActiveTab());
    }
  }

  /// Records an in-editor Markdown edit and schedules the 500ms debounced
  /// autosave (or queues into the offline pending draft queue if disconnected).
  void editTabContent(String tabKey, String nextRawContent) {
    final tab = _tabByKey(tabKey);
    if (tab == null || tab.workingRawContent == nextRawContent) {
      return;
    }
    editTabSnapshot(tabKey, markdown.MarkdownSnapshot.fromText(nextRawContent));
  }

  void editTabSnapshot(String tabKey, markdown.MarkdownSnapshot body) {
    final tab = _tabByKey(tabKey);
    if (tab == null || identical(tab._body, body)) return;
    if (tab.activeConflict != null) {
      _upsertTab(
        tab.copyWith(snapshot: body, isDirty: true),
        activate: false,
        bodyOnly: true,
      );
      return;
    }
    final isOffline = _activeClient == null;
    final updated = tab.copyWith(
      snapshot: body,
      isDirty: true,
      saveStatus: isOffline ? KbSaveStatus.offlineQueued : KbSaveStatus.dirty,
      clearSaveError: true,
    );
    _upsertTab(
      updated,
      activate: false,
      bodyOnly: tab.saveStatus != KbSaveStatus.error && tab.saveError == null,
    );

    _autosaveTimers.remove(tabKey)?.cancel();
    if (isOffline) {
      if (_queuedOfflineEdits.add(tab.editorSession)) {
        unawaited(
          _queueSave(
            tabKey,
            KbSnapshotReason.manual,
            offlineEditor: tab.editorSession,
          ),
        );
      }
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
    final outgoingPatch = {...tab.pendingProperties, ...propertiesPatch};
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
        outgoingPatch['type'] = noteType;
      }
    }

    final updated = tab.copyWith(
      workingProperties: Map<String, Object?>.unmodifiable(merged),
      pendingProperties: Map.unmodifiable(outgoingPatch),
      workingNoteType: noteType != null && noteType.isEmpty ? null : noteType,
      clearWorkingNoteType: noteType != null && noteType.isEmpty,
      isDirty: true,
      saveStatus: _activeClient == null
          ? KbSaveStatus.offlineQueued
          : KbSaveStatus.saving,
      clearSaveError: true,
    );
    _upsertTab(updated, activate: false);

    return saveTabNow(tabKey);
  }

  // An online write interrupted after publication must use the same receipt
  // when the editor is persisted as an offline draft. Keep the save trigger
  // (manual, timer or reconnect) out of the identity.
  KbNoteUpdateParams _withReceipt(KbNoteUpdateParams edit) {
    final data = edit.toJson()..remove('snapshotReason');
    return KbNoteUpdateParams.fromJson({
      ...data,
      if (edit.snapshotReason != null)
        'snapshotReason': edit.snapshotReason!.toJson(),
      'receiptId': kbSha256Utf8(jsonEncode(data)),
    });
  }

  /// Immediately persists the tab carrying `baseRevision` (no debounce delay).
  Future<bool> saveTabNow(
    String tabKey, {
    KbSnapshotReason snapshotReason = KbSnapshotReason.manual,
  }) => _queueSave(tabKey, snapshotReason);

  Future<bool> _queueSave(
    String tabKey,
    KbSnapshotReason snapshotReason, {
    Object? offlineEditor,
  }) {
    _autosaveTimers.remove(tabKey)?.cancel();
    final host = state.hostId;
    final previous = _saveTails[tabKey];
    Future<bool> write() async {
      if (previous != null) await previous;
      if (offlineEditor != null) _queuedOfflineEdits.remove(offlineEditor);
      if (_disposed || host != state.hostId) return false;
      if (offlineEditor != null &&
          !identical(offlineEditor, _tabByKey(tabKey)?.editorSession)) {
        return false;
      }
      try {
        final flush = _flushingDrafts;
        if (flush != null && _activeClient != null) await flush;
        if (_disposed || host != state.hostId) return false;
        return await _saveTabOnce(tabKey, snapshotReason);
      } catch (err) {
        if (_disposed || host != state.hostId) return false;
        final current = _tabByKey(tabKey);
        if (current != null) {
          _upsertTab(
            current.copyWith(
              saveStatus: KbSaveStatus.error,
              saveError: '草稿未能写入本机，请检查存储空间后重试。',
              isDirty: true,
            ),
            activate: false,
          );
        }
        return false;
      }
    }

    final result = write();
    _saveTails[tabKey] = result;
    return result.whenComplete(() {
      if (identical(_saveTails[tabKey], result)) _saveTails.remove(tabKey);
    });
  }

  Future<bool> _saveTabOnce(
    String tabKey,
    KbSnapshotReason snapshotReason,
  ) async {
    final tab = _tabByKey(tabKey);
    if (tab == null ||
        tab.activeConflict != null ||
        _fileOperations.contains(tabKey)) {
      return false;
    }
    if (!tab.isDirty && tab.pendingProperties.isEmpty) return true;
    final client = _activeClient;
    if (client == null) {
      final stored = offlineCache.getDraft(tab.kbId, tab.relPath);
      // A manual close queued behind an autosave can reuse the completed
      // write only for exactly the same revision, content and no new fields.
      if (tab.saveStatus == KbSaveStatus.offlineQueued &&
          stored != null &&
          stored.baseRevision == tab.baseRevision &&
          stored.baseSha256 == tab.note.contentSha256 &&
          tab.pendingProperties.isEmpty &&
          stored.rawContent == tab.workingRawContent) {
        return false;
      }
      await _enqueueTabAsOfflineDraft(tab);
      return false;
    }

    _upsertTab(
      tab.copyWith(saveStatus: KbSaveStatus.saving, clearSaveError: true),
      activate: false,
    );

    _inFlightOwnWrites.add(tabKey);
    final cache = offlineCache;
    final draftBeforeSave = cache.getDraft(tab.kbId, tab.relPath);
    try {
      final res = await client.updateNote(
        _withReceipt(
          KbNoteUpdateParams(
            kbId: tab.kbId,
            relPath: tab.relPath,
            baseRevision: tab.baseRevision,
            expectedSha256: tab.note.contentSha256,
            rawContent: tab.workingRawContent,
            properties: tab.pendingProperties.isEmpty
                ? null
                : tab.pendingProperties,
            noteType: tab.pendingProperties['type'] as String?,
            snapshotReason: snapshotReason,
          ),
        ),
      );
      if (_disposed || !identical(client, _activeClient)) return false;
      _recordOwnWrittenRevision(tabKey, res.note.summary.revision);
      await cache.cacheNote(tab.kbId, res.note);
      if (!_currentClient(client)) return false;
      if (draftBeforeSave != null) {
        await cache.removeDraft(
          tab.kbId,
          tab.relPath,
          expected: draftBeforeSave,
        );
      }
      if (!_currentClient(client) ||
          !identical(tab.editorSession, _tabByKey(tabKey)?.editorSession)) {
        return false;
      }
      _acknowledgeSave(
        tabKey,
        res.note,
        tab.workingRawContent,
        tab.pendingProperties,
      );
      state = state.copyWith(
        pendingDrafts: offlineCache.pendingDrafts,
        cachedNoteCount: offlineCache.cachedNoteCount,
      );
      return true;
    } on RpcRemoteException catch (err) {
      if (_disposed || !identical(client, _activeClient)) return false;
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
              saveError:
                  '检测到远端版本冲突（本地基于 r${tab.baseRevision}，远端已是 r${detail?.currentRevision ?? '?'}）',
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
      if (_disposed || !identical(client, _activeClient)) {
        return false;
      }
      if (_isOfflineTransportError(err)) {
        final latestTab = _tabByKey(tabKey) ?? tab;
        await _enqueueTabAsOfflineDraft(latestTab);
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
      if (identical(client, _activeClient)) _inFlightOwnWrites.remove(tabKey);
    }
  }

  void _acknowledgeSave(
    String key,
    KbNoteDetail saved,
    String submitted,
    Map<String, Object?> sentProperties,
  ) {
    final latest = _tabByKey(key);
    if (latest == null) return;
    final changes = Map.of(latest.pendingProperties)
      ..removeWhere(
        (k, v) => sentProperties.containsKey(k) && sentProperties[k] == v,
      );
    final properties = {..._extractPropertiesMap(saved.properties), ...changes}
      ..removeWhere((_, value) => value == null);
    final type = changes.containsKey('type')
        ? changes['type'] as String?
        : saved.summary.noteType;
    final newer = latest.workingRawContent != submitted;
    var raw = newer ? latest.workingRawContent : saved.rawContent;
    // The controller may have continued editing with the previous YAML prefix.
    // Carry forward only the newly typed body, never stale acknowledged fields.
    if (newer && sentProperties.isNotEmpty) {
      final oldPrefix = _notePrefix(latest.note);
      final newPrefix = _notePrefix(saved);
      if (raw.startsWith(oldPrefix) && oldPrefix != newPrefix) {
        raw = newPrefix + raw.substring(oldPrefix.length);
      }
    }
    final dirty = newer || changes.isNotEmpty;
    _upsertTab(
      latest.copyWith(
        note: saved,
        workingRawContent: raw,
        pendingProperties: Map.unmodifiable(changes),
        workingProperties: Map.unmodifiable(properties),
        workingNoteType: type,
        clearWorkingNoteType: type == null,
        isDirty: dirty,
        isOfflineCached: false,
        saveStatus: dirty ? KbSaveStatus.dirty : KbSaveStatus.saved,
        clearActiveConflict: true,
        hasPendingRemoteUpdate: false,
        clearRemotePendingRevision: true,
        clearSaveError: true,
        editorReloadVersion:
            latest.editorReloadVersion +
            (raw != latest.workingRawContent ? 1 : 0),
        lastSavedAt: ref.read(clockProvider)(),
      ),
      activate: false,
    );
  }

  static String _notePrefix(KbNoteDetail note) {
    if (!note.rawContent.endsWith(note.body)) return '';
    return note.rawContent.substring(
      0,
      note.rawContent.length - note.body.length,
    );
  }

  Future<void> _enqueueTabAsOfflineDraft(KbOpenTab tab) async {
    final propertiesPatch = tab.pendingProperties.isEmpty
        ? null
        : tab.pendingProperties;
    final noteTypePatch = tab.pendingProperties['type'] as String?;
    final cache = offlineCache;
    final now = ref.read(clockProvider)();
    final draftHostId = cache.hostId;
    await cache.hydrate();
    final existingDraft = cache.getDraft(tab.kbId, tab.relPath);

    Map<String, Object?>? mergedProps;
    if (existingDraft?.properties != null || propertiesPatch != null) {
      mergedProps = <String, Object?>{
        ...?existingDraft?.properties,
        ...?propertiesPatch,
      };
    }
    final mergedNoteType =
        (mergedProps != null &&
            mergedProps.containsKey('type') &&
            mergedProps['type'] == null)
        ? null
        : (noteTypePatch ?? existingDraft?.noteType);

    final draft = KbPendingDraft(
      hostId: draftHostId,
      kbId: tab.kbId,
      relPath: tab.relPath,
      baseRevision: tab.activeConflict?.expectedRevision ?? tab.baseRevision,
      baseSha256: tab.activeConflict != null && existingDraft != null
          ? existingDraft.baseSha256
          : tab.note.contentSha256,
      rawContent: tab.workingRawContent,
      properties: mergedProps,
      noteType: mergedNoteType,
      queuedAtIso:
          existingDraft?.rawContent == tab.workingRawContent &&
              existingDraft != null
          ? existingDraft.queuedAtIso
          : now.toUtc().toIso8601String(),
    );
    await cache.enqueueDraft(draft);
    if (!_disposed && state.hostId == draftHostId) {
      final latest = _tabByKey(tab.key);
      if (latest != null &&
          latest.activeConflict == null &&
          latest.workingRawContent == tab.workingRawContent &&
          latest.baseRevision == tab.baseRevision) {
        _upsertTab(
          latest.copyWith(
            saveStatus: KbSaveStatus.offlineQueued,
            isDirty: true,
            clearSaveError: true,
          ),
          activate: false,
        );
      }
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
      tab.copyWith(
        note: conflict.remoteNote,
        isDirty: true,
        clearActiveConflict: true,
        clearSaveError: true,
      ),
      activate: false,
    );
    final saved = await saveTabNow(tabKey);
    if (saved && !_disposed && identical(client, _activeClient)) {
      state = state.copyWith(statusMessage: '已保存本地版本。');
    }
    return saved;
  }

  /// Resolves an active conflict by adopting the latest remote revision.
  Future<void> resolveConflictUseRemote(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final conflict = tab?.activeConflict;
    if (tab == null || conflict == null) {
      return;
    }
    final remote = conflict.remoteNote;
    final cache = offlineCache;
    final draft = cache.getDraft(tab.kbId, tab.relPath);
    await cache.cacheNote(tab.kbId, remote);
    if (_disposed || !_sameEditor(tab)) return;
    if (draft != null) {
      await cache.removeDraft(tab.kbId, tab.relPath, expected: draft);
    }
    if (!_disposed && _sameEditor(tab)) {
      _upsertTab(
        tab.copyWith(
          note: remote,
          pendingProperties: const {},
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
      properties: tab.workingProperties.isEmpty ? null : tab.workingProperties,
      noteType: tab.workingNoteType,
    );
    if (created == null || _disposed) {
      return null;
    }
    if (!identical(client, _activeClient)) return null;
    final latest = _tabByKey(tabKey);
    if (latest?.workingRawContent == tab.workingRawContent &&
        identical(latest?.activeConflict, conflict)) {
      await resolveConflictUseRemote(tabKey);
    }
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
  Future<void> flushPendingDrafts() {
    final current = _flushingDrafts;
    if (current != null) return current;
    final client = _activeClient;
    if (client == null || _disposed) return Future<void>.value();
    final flush = _flushForClient(client);
    _flushingDrafts = flush;
    if (state.pendingDraftCount > 0) {
      state = state.copyWith(syncingDrafts: true);
    }
    return flush.whenComplete(() {
      if (identical(_flushingDrafts, flush)) {
        _flushingDrafts = null;
        if (_currentClient(client) && state.syncingDrafts) {
          state = state.copyWith(syncingDrafts: false);
        }
      }
    });
  }

  Future<void> _flushForClient(KbRpcClient client) async {
    bool connected() => !_disposed && identical(_activeClient, client);
    final saving = _savingDisconnectedTabs;
    if (saving != null) await saving;
    if (!connected()) return;
    await offlineCache.hydrate();
    if (!connected()) return;
    final drafts = offlineCache.pendingDrafts.values.toList(growable: false);
    if (drafts.isEmpty) {
      return;
    }
    final currentHostId = offlineCache.hostId;
    var needsTreeRefresh = false;

    try {
      for (final draft in drafts) {
        if (!connected()) {
          break;
        }
        if (currentHostId == null ||
            draft.hostId != currentHostId ||
            !identical(
              offlineCache.getDraft(draft.kbId, draft.relPath),
              draft,
            )) {
          continue;
        }
        final draftKey = KbOfflineCache.noteKeyFor(draft.kbId, draft.relPath);
        final sentProperties = {
          ...?draft.properties,
          if (draft.noteType != null) 'type': draft.noteType,
        };
        _inFlightOwnWrites.add(draftKey);
        try {
          final res = await client.updateNote(
            _withReceipt(
              KbNoteUpdateParams(
                kbId: draft.kbId,
                relPath: draft.relPath,
                baseRevision: draft.baseRevision,
                expectedSha256: draft.baseSha256,
                rawContent: draft.rawContent,
                body: draft.rawContent == null ? draft.body : null,
                properties: draft.properties,
                noteType: draft.noteType,
                snapshotReason: KbSnapshotReason.manual,
              ),
            ),
          );
          if (!connected()) return;
          _recordOwnWrittenRevision(draftKey, res.note.summary.revision);
          await offlineCache.cacheNote(draft.kbId, res.note);
          if (!connected()) return;
          await offlineCache.removeDraft(
            draft.kbId,
            draft.relPath,
            expected: draft,
          );
          if (!connected()) return;
          _acknowledgeSave(
            draftKey,
            res.note,
            draft.rawContent ?? draft.body ?? '',
            sentProperties,
          );
        } on RpcRemoteException catch (err) {
          if (!connected()) return;
          await _handleRpcFailure(err);
          if (!connected()) return;
          if (err.code == ErrorCode.conflict ||
              err.code == ErrorCode.notFound) {
            final copyContent = draft.rawContent ?? draft.body ?? '';
            final createdCopy = await _createConflictCopyOnHost(
              client: client,
              kbId: draft.kbId,
              originalRelPath: draft.relPath,
              queuedAt: draft.queuedAtIso,
              rawContent: copyContent,
              properties: draft.properties,
              noteType: draft.noteType,
            );
            if (!connected()) return;
            if (createdCopy == null) {
              await offlineCache.enqueueDraft(
                draft.copyWith(lastError: '冲突副本尚未确认，已保留草稿。请连接原主机后重试。'),
                expected: draft,
              );
              continue;
            }
            {
              final notice = KbConflictCopyNotice(
                kbId: draft.kbId,
                originalRelPath: draft.relPath,
                conflictCopyRelPath: createdCopy.summary.relPath,
                createdAtIso: ref
                    .read(clockProvider)()
                    .toUtc()
                    .toIso8601String(),
              );
              await offlineCache.rememberConflict(notice);
              if (!connected()) return;
              await offlineCache.removeDraft(
                draft.kbId,
                draft.relPath,
                expected: draft,
              );
              if (!connected()) return;
              needsTreeRefresh = true;
              // Refresh original open tab to latest remote state if open.
              try {
                final remoteRead = await client.readNote(
                  KbNoteReadParams(kbId: draft.kbId, relPath: draft.relPath),
                );
                if (!connected()) return;
                await offlineCache.cacheNote(draft.kbId, remoteRead.note);
                if (!connected()) return;
                final openTab = state.findTab(draft.kbId, draft.relPath);
                if (connected() &&
                    openTab != null &&
                    // Copy confirmation only belongs to this draft. A property
                    // edit queued behind this flush may leave the text identical.
                    (!openTab.isDirty ||
                        (openTab.workingRawContent == copyContent &&
                            openTab.pendingProperties.entries.every(
                              (field) =>
                                  sentProperties.containsKey(field.key) &&
                                  jsonEncode(sentProperties[field.key]) ==
                                      jsonEncode(field.value),
                            )))) {
                  _upsertTab(
                    openTab.copyWith(
                      note: remoteRead.note,
                      pendingProperties: const {},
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
              if (connected()) {
                state = state.copyWith(
                  conflictCopyNotices: offlineCache.conflictCopies,
                  statusMessage:
                      '离线草稿发生冲突，已自动另存为「${createdCopy.summary.relPath}」',
                );
              }
            }
          } else {
            await offlineCache.enqueueDraft(
              draft.copyWith(lastError: describeError(err)),
              expected: draft,
            );
          }
        } catch (err) {
          if (!connected() || _isOfflineTransportError(err)) {
            break;
          }
          await offlineCache.enqueueDraft(
            draft.copyWith(lastError: describeError(err)),
            expected: draft,
          );
        } finally {
          if (connected()) _inFlightOwnWrites.remove(draftKey);
        }
      }
      if (connected()) {
        state = state.copyWith(
          pendingDrafts: offlineCache.pendingDrafts,
          cachedNoteCount: offlineCache.cachedNoteCount,
        );
      }
      if (needsTreeRefresh && connected()) {
        await refreshTree();
      }
    } catch (err) {
      if (connected()) {
        state = state.copyWith(errorMessage: '草稿同步未完成，请检查连接或本机存储后重试。');
      }
    }
  }

  Future<KbNoteDetail?> _createConflictCopyOnHost({
    required KbRpcClient client,
    required KbId kbId,
    required String originalRelPath,
    String? queuedAt,
    required String rawContent,
    Map<String, Object?>? properties,
    String? noteType,
  }) async {
    final now =
        DateTime.tryParse(queuedAt ?? '')?.toLocal() ??
        ref.read(clockProvider)();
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
            receiptId: queuedAt == null
                ? null
                : kbSha256Utf8(
                    jsonEncode([
                      kbId,
                      copyPath,
                      queuedAt,
                      rawContent,
                      properties,
                      noteType,
                    ]),
                  ),
            body: rawContent,
            properties: properties,
            noteType: noteType,
          ),
        );
        if (!_currentClient(client)) return null;
        await offlineCache.cacheNote(kbId, created.note);
        return _currentClient(client) ? created.note : null;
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
  Future<void> dismissConflictCopyNotice(KbConflictCopyNotice notice) async {
    final cache = offlineCache;
    try {
      await cache.dismissConflict(notice);
      if (!_disposed && cache.hostId == state.hostId) {
        state = state.copyWith(conflictCopyNotices: cache.conflictCopies);
      }
    } catch (_) {
      if (!_disposed && cache.hostId == state.hostId) {
        reportError('无法保存已读状态，请重试。');
      }
    }
  }

  Future<bool> clearReadCache() async {
    final cache = offlineCache;
    try {
      await cache.clearReadCache();
      if (_disposed || cache.hostId != state.hostId) return false;
      state = state.copyWith(cachedNoteCount: cache.cachedNoteCount);
      return true;
    } catch (_) {
      if (!_disposed && cache.hostId == state.hostId) {
        reportError('无法清理阅读缓存，草稿仍保留。');
      }
      return false;
    }
  }

  void clearStatusMessage() {
    state = state.copyWith(clearStatusMessage: true);
  }

  void reportError(String message) {
    if (_disposed) {
      return;
    }
    state = state.copyWith(errorMessage: message);
  }

  void clearErrorMessage() {
    if (_disposed) {
      return;
    }
    state = state.copyWith(clearErrorMessage: true);
  }

  /// Reloads an open tab from Host when a remote update arrived while dirty.
  Future<void> reloadTabFromRemote(String tabKey) async {
    final tab = _tabByKey(tabKey);
    final client = _activeClient;
    if (tab == null || client == null) {
      return;
    }
    try {
      final cache = offlineCache;
      final draft = cache.getDraft(tab.kbId, tab.relPath);
      final res = await client.readNote(
        KbNoteReadParams(kbId: tab.kbId, relPath: tab.relPath),
      );
      if (!_currentClient(client) || !_sameEditor(tab)) return;
      await cache.cacheNote(tab.kbId, res.note);
      if (!_currentClient(client) || !_sameEditor(tab)) return;
      if (draft != null) {
        await cache.removeDraft(tab.kbId, tab.relPath, expected: draft);
      }
      if (_currentClient(client) && _sameEditor(tab)) {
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
      if (!_currentClient(client)) return;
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
      if (!_currentClient(client)) return null;
      final createdKey = '$kbId::${res.note.summary.relPath}';
      _lastOwnWrittenRevision[createdKey] = res.note.summary.revision;
      await offlineCache.cacheNote(kbId, res.note);
      if (!_currentClient(client)) return null;
      await refreshTree(kbId: kbId);
      if (!_currentClient(client)) return null;
      return openNote(res.note.summary.relPath, kbId: kbId);
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// 普通笔记从空白正文开始。视图新建时，主机可按类型填入默认模板。
  /// 文件名从「未命名」起自动避让，并打开标题编辑。
  Future<KbOpenTab?> createBlankNote({
    String? folderPrefix,
    String? noteType,
    List<String> tags = const <String>[],
  }) async {
    final existing = <String>{
      for (final tab in state.openTabs)
        if (tab.kbId == state.activeKbId) tab.relPath.toLowerCase(),
    };
    if (noteType != null &&
        (folderPrefix == null || folderPrefix.trim().isEmpty)) {
      for (final type in state.noteTypes) {
        if (type.slug == noteType) {
          folderPrefix = type.defaultFolder;
          break;
        }
      }
    }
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
    return createNote(relPath: candidate, noteType: noteType, tags: tags);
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
      sourceKbId: tab.kbId,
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
    bool? updateLinks,
    KbId? sourceKbId,
  }) async {
    final kbId = sourceKbId ?? state.activeKbId;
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
    final key = '$kbId::$fromRelPath';
    if (cleanTo == fromRelPath || _fileOperations.contains(key)) return null;
    final current = state.findTab(kbId, fromRelPath);
    if (current != null && (current.isDirty || _saveTails.containsKey(key))) {
      if (!await saveTabNow(key) ||
          _disposed ||
          !identical(client, _activeClient)) {
        return null;
      }
    }
    final openTab = state.findTab(kbId, fromRelPath);
    if (openTab?.isDirty == true ||
        openTab?.activeConflict != null ||
        offlineCache.getDraft(kbId, fromRelPath) != null) {
      state = state.copyWith(errorMessage: '请先保存当前笔记，再重命名。');
      return null;
    }
    if (!_fileOperations.add(key)) return null;
    try {
      final destination = state.findTab(kbId, cleanTo);
      if (destination != null && destination.isDirty) {
        if (!destination.hasPendingRemoteUpdate ||
            _saveTails.containsKey(destination.key)) {
          state = state.copyWith(errorMessage: '目标笔记有未保存的改动，请先处理。');
          return null;
        }
        // A deleted note can still have unsaved local text. Preserve it as a
        // separate conflict copy before reusing its path for a different note.
        final copy = await _createConflictCopyOnHost(
          client: client,
          kbId: kbId,
          originalRelPath: cleanTo,
          rawContent: destination.workingRawContent,
          properties: destination.pendingProperties.isEmpty
              ? null
              : destination.pendingProperties,
          noteType: destination.workingNoteType,
        );
        if (copy == null || _disposed || !identical(client, _activeClient)) {
          return null;
        }
        final savedDraft = offlineCache.getDraft(kbId, cleanTo);
        if (savedDraft != null &&
            savedDraft.rawContent == destination.workingRawContent) {
          await offlineCache.removeDraft(kbId, cleanTo, expected: savedDraft);
        }
        if (_disposed || !identical(client, _activeClient)) return null;
        final notice = KbConflictCopyNotice(
          kbId: kbId,
          originalRelPath: cleanTo,
          conflictCopyRelPath: copy.summary.relPath,
          createdAtIso: ref.read(clockProvider)().toUtc().toIso8601String(),
        );
        await offlineCache.rememberConflict(notice);
        if (!_currentClient(client)) return null;
        state = state.copyWith(
          pendingDrafts: offlineCache.pendingDrafts,
          conflictCopyNotices: offlineCache.conflictCopies,
        );
        if (!identical(state.findTab(kbId, cleanTo), destination)) return null;
      }
      if (offlineCache.getDraft(kbId, cleanTo) != null) {
        state = state.copyWith(errorMessage: '目标位置有离线草稿，请先完成同步。');
        return null;
      }
      final res = await client.renameNote(
        KbNoteRenameParams(
          kbId: kbId,
          fromRelPath: fromRelPath,
          toRelPath: cleanTo,
          baseRevision: openTab?.baseRevision,
          updateLinks: updateLinks,
        ),
      );
      if (_disposed || !identical(client, _activeClient)) return res;
      await offlineCache.removeCachedNote(kbId, fromRelPath);
      await offlineCache.cacheNote(kbId, res.note);
      if (_disposed || !identical(client, _activeClient)) return res;

      final latestTab = state.findTab(kbId, fromRelPath);
      if (latestTab != null) {
        final oldKey = latestTab.key;
        final pendingAutosave = _autosaveTimers.remove(oldKey);
        final hadPendingAutosave = pendingAutosave?.isActive ?? false;
        pendingAutosave?.cancel();
        final needsMerge =
            latestTab.isDirty &&
            latestTab.note.contentSha256 != res.note.contentSha256;
        final renamedTab = latestTab.copyWith(
          activeConflict: needsMerge
              ? KbConflictDetail(
                  kbId: kbId,
                  noteKey: res.note.summary.noteKey,
                  relPath: res.note.summary.relPath,
                  expectedRevision: latestTab.baseRevision,
                  currentRevision: res.note.summary.revision,
                  remoteNote: res.note,
                )
              : null,
          saveStatus: needsMerge ? KbSaveStatus.conflict : latestTab.saveStatus,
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
            if (t.key == oldKey) renamedTab else if (t.key != renamedTab.key) t,
        ];
        state = state.copyWith(
          openTabs: List<KbOpenTab>.unmodifiable(nextTabs),
          activeTabKey: state.activeTabKey == oldKey
              ? renamedTab.key
              : state.activeTabKey,
        );
        if (!needsMerge && (latestTab.isDirty || hadPendingAutosave)) {
          _scheduleAutosave(renamedTab.key);
        }
      }

      final backlinkMsg = res.updatedBacklinks > 0
          ? '，已自动更新 ${res.updatedBacklinks} 处双链引用'
          : '';
      state = state.copyWith(
        statusMessage: '已重命名为 ${res.note.summary.relPath}$backlinkMsg',
      );
      await Future.wait([refreshTree(kbId: kbId), loadBookmarks(kbId: kbId)]);
      if (!_disposed && state.activeTab != null) {
        unawaited(loadInspectorForActiveTab());
      }
      return res;
    } catch (err) {
      if (_disposed || !identical(client, _activeClient)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (identical(client, _activeClient)) {
        _fileOperations.remove(key);
        if (!_disposed && _tabByKey(key)?.isDirty == true) {
          _scheduleAutosave(key);
        }
      }
    }
  }

  /// Soft-deletes a note into the KB Trash via `kb.note.delete`.
  Future<bool> deleteNote(String relPath, {KbId? sourceKbId}) async {
    final kbId = sourceKbId ?? state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return false;
    }
    final deletedKey = '$kbId::$relPath';
    final openTab = state.findTab(kbId, relPath);
    if (openTab?.isDirty == true ||
        openTab?.activeConflict != null ||
        _saveTails.containsKey(deletedKey) ||
        _inFlightOwnWrites.contains(deletedKey) ||
        offlineCache.getDraft(kbId, relPath) != null ||
        !_fileOperations.add(deletedKey)) {
      state = state.copyWith(errorMessage: '这篇笔记还有未保存的改动，请先保存再移入回收站。');
      return false;
    }
    try {
      await client.deleteNote(
        KbNoteDeleteParams(
          kbId: kbId,
          relPath: relPath,
          baseRevision: openTab?.baseRevision,
        ),
      );
      if (_disposed || !identical(client, _activeClient)) return true;
      _lastOwnWrittenRevision.remove(deletedKey);
      _inFlightOwnWrites.remove(deletedKey);
      await offlineCache.removeCachedNote(kbId, relPath);
      if (_disposed || !identical(client, _activeClient)) return true;
      final latest = _tabByKey(deletedKey);
      if (latest != null && latest.isDirty) {
        _autosaveTimers.remove(deletedKey)?.cancel();
        _upsertTab(
          latest.copyWith(
            hasPendingRemoteUpdate: true,
            saveError: '原笔记已移入回收站，新的编辑已保留。',
          ),
          activate: false,
        );
        await _enqueueTabAsOfflineDraft(latest);
      } else if (latest != null) {
        _removeTab(deletedKey);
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
    } finally {
      if (identical(client, _activeClient)) _fileOperations.remove(deletedKey);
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
      if (!_currentClient(client)) return;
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
      if (!_currentClient(client)) return false;
      await Future.wait<void>(<Future<void>>[
        refreshTree(kbId: kbId),
        loadTrash(kbId: kbId),
      ]);
      if (!_disposed) {
        state = state.copyWith(statusMessage: '已从回收站恢复：${res.relPath}');
      }
      return res.restored;
    } catch (err) {
      if (!_currentClient(client)) return false;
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
      if (!_currentClient(client)) return 0;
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
      if (!_currentClient(client)) return 0;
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

  void clearSearch() {
    ++_searchGeneration;
    state = state.copyWith(
      searchQueryText: '',
      clearSearchProperty: true,
      searchRelated: false,
      clearSearchFolderPrefix: true,
      clearSearchTagFilter: true,
      clearSearchTypeFilter: true,
      clearSearchCursor: true,
      searchHits: const [],
      searchTotalCount: 0,
      isSearching: false,
    );
  }

  Future<void> searchNotes({
    String? text,
    String? folderPrefix,
    bool clearFolder = false,
    String? tag,
    bool clearTag = false,
    String? noteType,
    bool clearType = false,
    KbSearchProperty? property,
    bool clearProperty = false,
    bool? related,
    bool loadMore = false,
  }) async {
    final cursor = loadMore ? state.nextSearchCursor : null;
    if (loadMore && (cursor == null || state.isSearching)) return;
    final kbId = state.activeKbId;
    final client = _activeClient;
    final generation = ++_searchGeneration;
    bool current() =>
        !_disposed &&
        generation == _searchGeneration &&
        identical(client, _activeClient) &&
        state.activeKbId == kbId;
    final nextText = text ?? state.searchQueryText;
    final nextFolder = clearFolder
        ? null
        : folderPrefix ?? state.searchFolderPrefix;
    final nextTag = clearTag ? null : tag ?? state.searchTagFilter;
    final nextType = clearType ? null : noteType ?? state.searchTypeFilter;
    final nextProperty = clearProperty
        ? null
        : property ?? state.searchProperty;
    final includeRelated = related ?? state.searchRelated;

    state = state.copyWith(
      searchQueryText: nextText,
      searchFolderPrefix: nextFolder,
      clearSearchFolderPrefix: nextFolder == null,
      searchTagFilter: nextTag,
      clearSearchTagFilter: nextTag == null,
      searchTypeFilter: nextType,
      searchProperty: nextProperty,
      clearSearchProperty: nextProperty == null,
      searchRelated: includeRelated,
      clearSearchTypeFilter: nextType == null,
      isSearching: true,
      clearSearchCursor: !loadMore,
      searchHits: loadMore ? state.searchHits : const [],
      searchTotalCount: loadMore ? state.searchTotalCount : 0,
      clearErrorMessage: true,
    );

    if (kbId == null || client == null) {
      final words = <String>[];
      final tags = <String>{?nextTag};
      for (final term in nextText.trim().split(RegExp(r'\s+'))) {
        if (term.startsWith('#') && !term.startsWith('##') && term.length > 1) {
          tags.add(term.substring(1));
        } else if (term.isNotEmpty) {
          words.add(term.toLowerCase());
        }
      }
      final offlineHits = <KbSearchHit>[];
      for (final cached in offlineCache.recentNotesNewestFirst) {
        if (cached.kbId != kbId) continue;
        final note = cached.detail.summary;
        if (!tags.every(
          (tag) => note.tags.any((t) => t == tag || t.startsWith('$tag/')),
        )) {
          continue;
        }
        if (nextFolder != null &&
            nextFolder.isNotEmpty &&
            !note.relPath.startsWith(
              nextFolder.endsWith('/') ? nextFolder : '$nextFolder/',
            )) {
          continue;
        }
        final draft = offlineCache.getDraft(cached.kbId, note.relPath);
        final tab = state.findTab(cached.kbId, note.relPath);
        final effectiveType = tab != null
            ? tab.workingNoteType
            : draft?.properties?.containsKey('type') == true
            ? draft!.properties!['type']
            : draft?.noteType ?? note.noteType;
        if (nextType != null && effectiveType != nextType) continue;
        // A pending draft contains just a property patch. Preserve untouched
        // cached fields and honor explicit removals in the patch.
        if (nextProperty != null &&
            !nextProperty.matches(
              tab?.workingProperties ??
                  {
                    ..._extractPropertiesMap(cached.detail.properties),
                    ...?draft?.properties,
                  },
            )) {
          continue;
        }
        final raw = (tab?.isDirty ?? false)
            ? tab?.workingRawContent
            : draft?.rawContent;
        final body = raw == null
            ? draft?.body ?? cached.detail.body
            : markdown.DocumentBuffer.fromMarkdown(
                raw,
              ).blocks.map((b) => b.source).join('\n');
        final fields = [
          note.relPath,
          note.title,
          ...note.aliases,
          ...note.tags,
          body,
        ].join('\n').toLowerCase();
        if (!words.every(fields.contains)) continue;
        offlineHits.add(
          KbSearchHit(
            kbId: cached.kbId,
            note: note,
            score: 1,
            snippet: String.fromCharCodes(
              body.runes.take(100),
            ).replaceAll('\n', ' '),
          ),
        );
      }
      state = state.copyWith(
        searchHits: List.unmodifiable(offlineHits),
        searchTotalCount: offlineHits.length,
        clearSearchCursor: true,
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
            matchAll: !includeRelated,
            filter: nextProperty?.condition,
            folderPrefix: nextFolder,
            tags: [?nextTag],
            noteTypes: [?nextType],
            limit: KbConstants.defaultSearchLimit,
            cursor: cursor,
          ),
        ),
      );
      if (!current()) return;
      final hits = <String, KbSearchHit>{
        if (loadMore)
          for (final hit in state.searchHits) hit.note.noteKey: hit,
        for (final hit in res.hits)
          if (hit.kbId == kbId) hit.note.noteKey: hit,
      };
      state = state.copyWith(
        searchHits: List.unmodifiable(hits.values),
        searchTotalCount: res.totalCount,
        nextSearchCursor: res.nextCursor,
        clearSearchCursor: res.nextCursor == null || res.nextCursor == cursor,
        isSearching: false,
      );
    } catch (err) {
      if (!current()) return;
      await _handleRpcFailure(err);
      if (current()) {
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
    if (state.activeKbId != targetKbId) return;
    final generation = ++_bookmarksGeneration;
    try {
      final res = await client.listBookmarks(
        KbBookmarksListParams(kbId: targetKbId),
      );
      if (!_disposed &&
          generation == _bookmarksGeneration &&
          state.activeKbId == targetKbId) {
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
    final exists = state.bookmarks.any(
      (b) => b.kind == 'note' && b.target == relPath,
    );
    final nextItems = exists
        ? state.bookmarks
              .where((b) => b.kind != 'note' || b.target != relPath)
              .toList()
        : <KbBookmarkItem>[
            ...state.bookmarks,
            KbBookmarkItem(kind: 'note', target: relPath, title: title),
          ];
    try {
      final res = await client.setBookmarks(
        KbBookmarksSetParams(
          kbId: kbId,
          items: nextItems,
          changedNote: relPath,
        ),
      );
      if (!_disposed &&
          identical(client, _activeClient) &&
          state.activeKbId == kbId) {
        ++_bookmarksGeneration;
        state = state.copyWith(
          bookmarks: List<KbBookmarkItem>.unmodifiable(res.items),
          statusMessage: exists ? '已取消书签' : '已加入书签',
        );
      }
    } catch (err) {
      if (!_currentClient(client)) return;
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
      if (!_currentClient(client)) return null;
      await offlineCache.cacheNote(kbId, res.note);
      if (!_currentClient(client)) return null;
      if (res.created) {
        await refreshTree(kbId: kbId);
        if (!_currentClient(client)) return null;
      }
      final tab = await openNote(res.note.summary.relPath, kbId: kbId);
      if (!_disposed && res.created) {
        state = state.copyWith(
          statusMessage: '已创建今日日记：${res.note.summary.relPath}',
        );
      }
      return tab;
    } catch (err) {
      if (!_currentClient(client)) return null;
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
          if (!_currentClient(client) || state.activeTabKey != tabKey) {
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
          if (_currentClient(client) && state.activeTabKey == tabKey) {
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
          if (!_currentClient(client) || state.activeTabKey != tabKey) {
            return;
          }
          state = state.copyWith(
            historySnapshots: List<KbSnapshotSummary>.unmodifiable(
              hist.snapshots,
            ),
            isLoadingHistory: false,
          );
        } catch (_) {
          if (_currentClient(client) && state.activeTabKey == tabKey) {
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
      if (!_currentClient(client)) return null;
      if (!_disposed) {
        state = state.copyWith(
          activeHistoryDiff: res,
          isLoadingHistoryDiff: false,
        );
      }
      return res;
    } catch (err) {
      if (!_currentClient(client)) return null;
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
      if (!_currentClient(client)) return false;
      await _refreshRestoredTabs(client, tab.kbId, res.restoredPaths);
      if (_currentClient(client)) {
        state = state.copyWith(
          clearActiveHistoryDiff: true,
          statusMessage: '已恢复历史快照（共恢复 ${res.restoredCount} 篇笔记）',
        );
      }
      return res.restoredCount > 0;
    } catch (err) {
      if (!_currentClient(client)) return false;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  /// Restores an entire atomic Agent batch snapshot group via `batchGroupId`.
  Future<bool> restoreHistoryBatch(String batchGroupId) async {
    final kbId = state.activeTab?.kbId ?? state.activeKbId;
    final client = _activeClient;
    if (kbId == null || client == null) {
      return false;
    }
    try {
      final res = await client.restoreHistory(
        KbHistoryRestoreParams(kbId: kbId, batchGroupId: batchGroupId),
      );
      if (!_currentClient(client)) return false;
      await refreshTree(kbId: kbId);
      await _refreshRestoredTabs(client, kbId, res.restoredPaths);
      if (_currentClient(client)) {
        state = state.copyWith(
          clearActiveHistoryDiff: true,
          statusMessage: '已整组回滚批次快照（共恢复 ${res.restoredCount} 篇笔记）',
        );
      }
      return res.restoredCount > 0;
    } catch (err) {
      if (!_currentClient(client)) return false;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  Future<void> _refreshRestoredTabs(
    KbRpcClient client,
    KbId library,
    List<String> paths,
  ) async {
    if (!_currentClient(client)) return;
    final restored = paths.toSet();
    for (final tab in state.openTabs.toList(growable: false)) {
      if (!_currentClient(client)) return;
      if (tab.kbId != library ||
          !restored.contains(tab.relPath) ||
          !_sameEditor(tab)) {
        continue;
      }
      if (tab.isDirty ||
          tab.pendingProperties.isNotEmpty ||
          tab.activeConflict != null ||
          _saveTails.containsKey(tab.key)) {
        _upsertTab(tab.copyWith(hasPendingRemoteUpdate: true), activate: false);
        continue;
      }
      await reloadTabFromRemote(tab.key);
    }
    final active = state.activeTab;
    if (_currentClient(client) &&
        active != null &&
        active.kbId == library &&
        restored.contains(active.relPath)) {
      await loadInspectorForActiveTab();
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
  // Slice 5: Force-Directed Graph, Declarative Data Views, Note Types, Templates
  // ---------------------------------------------------------------------------

  /// Loads 1–2 hop local neighborhood graph for the active note via `kb.graph.local`.
  Future<KbGraphResult?> loadLocalGraph({
    int? depth,
    bool includeGhosts = true,
    int maxNodes = 200,
  }) async {
    final tab = state.activeTab;
    final client = _activeClient;
    final effectiveDepth = (depth ?? state.localGraphDepth).clamp(1, 2);
    if (tab == null || client == null) {
      if (!_disposed) {
        state = state.copyWith(
          localGraphDepth: effectiveDepth,
          isLoadingLocalGraph: false,
        );
      }
      return null;
    }
    if (!_disposed) {
      state = state.copyWith(
        localGraphDepth: effectiveDepth,
        isLoadingLocalGraph: true,
      );
    }
    try {
      final res = await client.localGraph(
        KbGraphLocalParams(
          kbId: tab.kbId,
          relPath: tab.relPath,
          depth: effectiveDepth,
          includeGhosts: includeGhosts,
          maxNodes: maxNodes,
        ),
      );
      if (!_currentClient(client)) return null;
      if (!_disposed && state.activeTab?.key == tab.key) {
        state = state.copyWith(
          localGraph: res,
          localGraphDepth: effectiveDepth,
          isLoadingLocalGraph: false,
        );
      }
      return res;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(
          isLoadingLocalGraph: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Loads the global Knowledge Base graph via `kb.graph.global` with optional
  /// filters (note types, tags, folder prefix, ghost nodes).
  Future<KbGraphResult?> loadGlobalGraph({
    KbId? kbId,
    bool includeGhosts = true,
    String? folderPrefix,
    List<String> tags = const <String>[],
    List<String> noteTypes = const <String>[],
    int maxNodes = 800,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    if (!_disposed && state.activeKbId == targetKbId) {
      state = state.copyWith(isLoadingGlobalGraph: true);
    }
    try {
      final res = await client.globalGraph(
        KbGraphGlobalParams(
          kbId: targetKbId,
          includeGhosts: includeGhosts,
          folderPrefix: folderPrefix != null && folderPrefix.trim().isNotEmpty
              ? folderPrefix.trim()
              : null,
          tags: tags,
          noteTypes: noteTypes,
          maxNodes: maxNodes,
        ),
      );
      if (!_currentClient(client)) return null;
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(globalGraph: res, isLoadingGlobalGraph: false);
      }
      return res;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(
          isLoadingGlobalGraph: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Loads saved declarative Data Views via `kb.view.list`.
  Future<void> loadViews({KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return;
    }
    try {
      final res = await client.listViews(KbViewListParams(kbId: targetKbId));
      if (!_currentClient(client)) return;
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          dataViews: List<KbDataView>.unmodifiable(res.views),
        );
      }
    } catch (_) {}
  }

  /// Collect bounded RPC pages for a single visible data view. Ignore late
  /// pages on re-query, host replacement, or widget dismissal.
  Future<KbViewQueryResult?> queryCompleteDataView({
    required KbId kbId,
    required KbDataView view,
    bool Function()? current,
  }) async {
    final client = _activeClient;
    if (client == null) return null;
    final rows = <String, KbViewRow>{};
    final groups = <String?, KbViewGroup>{};
    final groupedRows = <String?, Map<String, KbViewRow>>{};
    final cursors = <String>{};
    String? cursor;
    KbViewQueryResult? page;
    do {
      page = await queryDataView(
        kbId: kbId,
        inlineView: view,
        limit: 200,
        cursor: cursor,
      );
      if (page == null ||
          _disposed ||
          !identical(client, _activeClient) ||
          current?.call() == false) {
        return null;
      }
      final before = rows.length;
      for (final row in page.rows) {
        rows[row.note.relPath] = row;
      }
      for (final group in page.groups) {
        groups[group.key] = group;
        final bucket = groupedRows.putIfAbsent(group.key, () => {});
        for (final row in group.rows) {
          bucket[row.note.relPath] = row;
        }
      }
      cursor = page.nextCursor;
      if (rows.length == before && cursor != null) return null;
    } while (cursor != null && cursors.add(cursor));
    if (cursor != null) return null;
    return KbViewQueryResult(
      view: view,
      columns: page.columns,
      totalCount: page.totalCount,
      rows: rows.values.toList(growable: false),
      groups: [
        for (final g in groups.values)
          KbViewGroup(
            key: g.key,
            label: g.label,
            totalCount: g.totalCount,
            rows: groupedRows[g.key]!.values.toList(growable: false),
          ),
      ],
    );
  }

  /// Runs an authoritative Data View query (`slug` or `inlineView`) on Host.
  Future<KbViewQueryResult?> queryDataView({
    KbId? kbId,
    String? slug,
    KbDataView? inlineView,
    int? limit,
    String? cursor,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    try {
      return await client.queryView(
        KbViewQueryParams(
          kbId: targetKbId,
          slug: slug,
          inlineView: inlineView,
          limit: limit,
          cursor: cursor,
        ),
      );
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Creates or updates a saved Data View via `kb.view.upsert`.
  Future<KbDataView?> upsertDataView(
    KbDataView view, {
    KbId? kbId,
    KbDataView? expectedView,
    bool createOnly = false,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    try {
      final res = await client.upsertView(
        KbViewUpsertParams(
          kbId: targetKbId,
          view: view,
          expectedView: expectedView,
          createOnly: createOnly ? true : null,
        ),
      );
      if (!_currentClient(client)) return null;
      await loadViews(kbId: targetKbId);
      if (!_disposed) {
        state = state.copyWith(statusMessage: '已保存视图「${res.view.name}」');
      }
      return res.view;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Deletes a saved Data View via `kb.view.delete`.
  Future<bool> deleteDataView(String slug, {KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return false;
    }
    try {
      final res = await client.deleteView(
        KbViewDeleteParams(kbId: targetKbId, slug: slug),
      );
      if (!_currentClient(client)) return false;
      await loadViews(kbId: targetKbId);
      return res.deleted;
    } catch (err) {
      if (!_currentClient(client)) return false;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  /// Creates or updates a strong-typed `KbNoteType` schema via `kb.type.upsert`.
  Future<KbNoteType?> upsertNoteType(KbNoteType noteType, {KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    try {
      final res = await client.upsertType(
        KbTypeUpsertParams(kbId: targetKbId, noteType: noteType),
      );
      if (!_currentClient(client)) return null;
      await _loadTypesBestEffort(targetKbId);
      if (!_disposed) {
        state = state.copyWith(statusMessage: '已保存笔记类型「${res.noteType.name}」');
      }
      return res.noteType;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Deletes a `KbNoteType` schema via `kb.type.delete`.
  Future<bool> deleteNoteType(String slug, {KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return false;
    }
    try {
      final res = await client.deleteType(
        KbTypeDeleteParams(kbId: targetKbId, slug: slug),
      );
      if (!_currentClient(client)) return false;
      await _loadTypesBestEffort(targetKbId);
      return res.deleted;
    } catch (err) {
      if (!_currentClient(client)) return false;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    }
  }

  /// Updates structured YAML Frontmatter properties for any note by [relPath]
  /// (used by Data View inline Table cell editing and Board column moves).
  Future<KbNoteDetail?> updateNotePropertiesByPath({
    required String relPath,
    required int baseRevision,
    required Map<String, Object?> propertiesPatch,
    String? noteType,
    KbId? kbId,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    final openTab = state.findTab(targetKbId, relPath);
    if (openTab != null) {
      final ok = await updateTabProperties(
        openTab.key,
        propertiesPatch: propertiesPatch,
        noteType: noteType,
      );
      return ok ? _tabByKey(openTab.key)?.note : null;
    }
    final writeKey = '$targetKbId::$relPath';
    _inFlightOwnWrites.add(writeKey);
    try {
      final outgoing = Map<String, Object?>.of(propertiesPatch);
      if (noteType != null && noteType.isEmpty) {
        outgoing['type'] = null;
      }
      final res = await client.updateNote(
        KbNoteUpdateParams(
          kbId: targetKbId,
          relPath: relPath,
          baseRevision: baseRevision,
          properties: outgoing,
          noteType: noteType != null && noteType.isNotEmpty ? noteType : null,
          snapshotReason: KbSnapshotReason.manual,
        ),
      );
      if (!_currentClient(client)) return null;
      _recordOwnWrittenRevision(writeKey, res.note.summary.revision);
      await offlineCache.cacheNote(targetKbId, res.note);
      if (!_currentClient(client)) return null;
      return res.note;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (identical(client, _activeClient)) _inFlightOwnWrites.remove(writeKey);
    }
  }

  /// Fetches note types for an arbitrary [kbId] without mutating `activeKbId`.
  Future<List<KbNoteType>> fetchTypesForKb(KbId kbId) async {
    final client = _activeClient;
    if (client == null) {
      return kbId == state.activeKbId ? state.noteTypes : const <KbNoteType>[];
    }
    try {
      final res = await client.listTypes(KbTypeListParams(kbId: kbId));
      if (!_currentClient(client)) return const [];
      return List<KbNoteType>.unmodifiable(res.types);
    } catch (_) {
      return const <KbNoteType>[];
    }
  }

  /// Fetches templates for an arbitrary [kbId] without mutating `activeKbId`.
  Future<List<KbTemplateSummary>> fetchTemplatesForKb(KbId kbId) async {
    final client = _activeClient;
    if (client == null) {
      return kbId == state.activeKbId
          ? state.templates
          : const <KbTemplateSummary>[];
    }
    try {
      final res = await client.listTemplates(KbTemplateListParams(kbId: kbId));
      if (!_currentClient(client)) return const [];
      return List<KbTemplateSummary>.unmodifiable(res.templates);
    } catch (_) {
      return const <KbTemplateSummary>[];
    }
  }

  /// Loads available `.pigcode-kb/templates/` entries via `kb.template.list`.
  Future<void> loadTemplates({KbId? kbId}) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return;
    }
    try {
      final res = await client.listTemplates(
        KbTemplateListParams(kbId: targetKbId),
      );
      if (!_currentClient(client)) return;
      if (!_disposed && state.activeKbId == targetKbId) {
        state = state.copyWith(
          templates: List<KbTemplateSummary>.unmodifiable(res.templates),
        );
      }
    } catch (_) {}
  }

  /// Creates and opens a new note from a template via `kb.template.apply`.
  Future<KbOpenTab?> applyTemplateCreateNote({
    required String slug,
    required String targetRelPath,
    String? title,
    Map<String, String>? variables,
    KbId? kbId,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    var cleanRel = targetRelPath.trim().replaceAll('\\', '/');
    while (cleanRel.startsWith('/')) {
      cleanRel = cleanRel.substring(1);
    }
    if (cleanRel.isEmpty) {
      return null;
    }
    if (!cleanRel.toLowerCase().endsWith('.md')) {
      cleanRel = '$cleanRel.md';
    }
    try {
      final res = await client.applyTemplate(
        KbTemplateApplyParams(
          kbId: targetKbId,
          slug: slug,
          targetRelPath: cleanRel,
          title: title?.trim().isNotEmpty == true ? title!.trim() : null,
          variables: variables != null && variables.isNotEmpty
              ? variables
              : null,
          createNote: true,
        ),
      );
      if (!_currentClient(client)) return null;
      if (res.note != null) {
        final createdKey = '$targetKbId::${res.note!.summary.relPath}';
        _lastOwnWrittenRevision[createdKey] = res.note!.summary.revision;
        await offlineCache.cacheNote(targetKbId, res.note!);
        if (!_currentClient(client)) return null;
      }
      await refreshTree(kbId: targetKbId);
      if (!_currentClient(client)) return null;
      final tab = await openNote(res.relPath, kbId: targetKbId);
      if (!_disposed && tab != null) {
        state = state.copyWith(statusMessage: '已按模板创建「${tab.title}」');
      }
      return tab;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Renders a template without creating a file (`createNote: false`) so it
  /// can be inserted into an already-open note via `/` slash completion.
  Future<String?> renderTemplateSnippet({
    required String slug,
    required String targetRelPath,
    String? title,
    Map<String, String>? variables,
    KbId? kbId,
  }) async {
    final targetKbId = kbId ?? state.activeKbId;
    final client = _activeClient;
    if (targetKbId == null || client == null) {
      return null;
    }
    try {
      final res = await client.applyTemplate(
        KbTemplateApplyParams(
          kbId: targetKbId,
          slug: slug,
          targetRelPath: targetRelPath,
          title: title,
          variables: variables != null && variables.isNotEmpty
              ? variables
              : null,
          createNote: false,
        ),
      );
      if (!_currentClient(client)) return null;
      return res.renderedContent;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  // ---------------------------------------------------------------------------
  // Slice 6: Thread ↔ KB Distill & Staged `@` Mentions
  // ---------------------------------------------------------------------------

  /// A pending preview belongs to a single live host.
  KbRpcClient? scopedClient(HostId host) =>
      !_disposed && state.isOnline && state.hostId == host
      ? _activeClient
      : null;

  KbRpcClient? askClient(HostId host) => scopedClient(host);

  Future<KbOpenTab?> openAskCitation(
    KbAskSource source,
    KbNoteDetail note,
    KbAskScope scope,
    KbRpcClient client,
  ) async {
    final hit = source.hit;
    bool allowed() =>
        identical(askClient(scope.hostId), client) &&
        scope.kbIds.contains(hit.kbId) &&
        state.canMention(hit.kbId, scope.hostId, scope.projectId);
    if (!allowed() ||
        hit.passage == null ||
        hit.note.noteKey != note.summary.noteKey ||
        hit.note.revision != note.summary.revision ||
        hit.note.relPath != note.summary.relPath ||
        hit.note.contentSha256 != note.contentSha256) {
      return null;
    }
    if (state.activeKbId != hit.kbId) await selectKb(hit.kbId);
    if (!allowed()) return null;
    final tab = await openNote(
      hit.note.relPath,
      fromSearch: hit,
      verifiedCitation: note,
    );
    if (tab == null || !allowed()) return null;
    revealSourceBlock(tab, hit.passage!.blockIndex);
    return tab;
  }

  /// Calls `kb.distill.preview` to assemble a structured note draft from a
  /// Thread or Run with automatic `source` provenance.
  Future<KbDistillDraft?> previewDistill(KbDistillPreviewParams params) async {
    final client = _activeClient;
    if (client == null) {
      if (!_disposed) {
        state = state.copyWith(errorMessage: '请先连接主机后再沉淀会话内容。');
      }
      return null;
    }
    try {
      final res = await client.distillPreview(params);
      if (!_currentClient(client)) return null;
      return res.draft;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Persists a reviewed distill draft into the target KB via `kb.distill.commit`.
  Future<KbNoteDetail?> commitDistill(KbDistillCommitParams params) async {
    final client = _activeClient;
    if (client == null) {
      return null;
    }
    try {
      final res = await client.distillCommit(params);
      if (!_currentClient(client)) return null;
      final createdKey = '${params.kbId}::${res.note.summary.relPath}';
      _lastOwnWrittenRevision[createdKey] = res.note.summary.revision;
      await offlineCache.cacheNote(params.kbId, res.note);
      if (!_currentClient(client)) return null;
      if (state.activeKbId == params.kbId) {
        await refreshTree(kbId: params.kbId);
        if (!_currentClient(client)) return null;
      }
      if (!_disposed) {
        state = state.copyWith(
          statusMessage: '已沉淀到知识库「${kbFilenameStem(res.note.summary.relPath)}」',
        );
      }
      return res.note;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Candidate search never changes the workspace, active tab or the note
  /// search cursor. Recheck the library list after waiting for the host.
  Future<KbSearchResult> searchMentionNotes({
    required HostId? host,
    required ProjectId? project,
    required String text,
    KbId? library,
    String? cursor,
  }) async {
    const empty = KbSearchResult(hits: [], totalCount: 0);
    final client = _activeClient;
    if (client == null || host == null || text.trim().isEmpty) return empty;
    final ids = [
      for (final kb in state.kbs)
        if ((library == null || kb.id == library) &&
            state.canMention(kb.id, host, project))
          kb.id,
    ];
    // A missing scope in kb.search would default to all libraries.
    if (ids.isEmpty) return empty;
    final result = await client.search(
      KbSearchParams(
        kbIds: ids,
        query: KbSearchQuery(
          mentionScope: KbMentionScope(hostId: host, projectId: project),
          text: text.trim(),
          matchAll: true,
          limit: 24,
          cursor: cursor,
        ),
      ),
    );
    if (!_currentClient(client) || state.hostId != host) return empty;
    final hits = [
      for (final h in result.hits)
        if (ids.contains(h.kbId) &&
            state.canMention(h.kbId, host, project) &&
            !h.matchedFields.contains('graph'))
          h,
    ];
    return KbSearchResult(
      hits: hits,
      totalCount: hits.length,
      nextCursor: result.nextCursor == cursor ? null : result.nextCursor,
    );
  }

  /// A picker can inspect another visible library without switching the
  /// active workspace or discarding its drafts, search or scroll position.
  Future<List<KbTreeNode>> mentionTree(
    KbId id,
    HostId? host,
    ProjectId? project,
  ) async {
    final client = _activeClient;
    if (client == null || !state.canMention(id, host, project)) return const [];
    final result = await client.tree(
      KbTreeParams(kbId: id, includeAssets: false),
    );
    if (!_currentClient(client) ||
        result.kbId != id ||
        !state.canMention(id, host, project)) {
      return const [];
    }
    return result.root;
  }

  /// Stages a KB reference chip (`@note:`, `@kb:`, etc.) to be picked up by
  /// the active Thread Composer (e.g. from KB Editor「发送到会话」).
  void stageThreadMention(KbMentionRef refItem) {
    if (_disposed) {
      return;
    }
    final kb = state.kbs
        .where((k) => k.id == refItem.kbId && k.hostId == state.hostId)
        .firstOrNull;
    if (kb == null || (refItem.hostId != null && refItem.hostId != kb.hostId)) {
      return;
    }
    refItem = refItem.inLibrary(kb);
    if (state.stagedThreadMentions.any(
      (m) => m.uniqueKey == refItem.uniqueKey,
    )) {
      state = state.copyWith(statusMessage: '已暂存 ${refItem.chipLabel} 到会话输入框');
      return;
    }
    state = state.copyWith(
      stagedThreadMentions: List<KbMentionRef>.unmodifiable(<KbMentionRef>[
        ...state.stagedThreadMentions,
        refItem,
      ]),
      statusMessage: '已暂存 ${refItem.chipLabel} 到会话输入框',
    );
  }

  void removeStagedThreadMention(String uniqueKey) {
    if (_disposed) {
      return;
    }
    state = state.copyWith(
      stagedThreadMentions: List<KbMentionRef>.unmodifiable(
        state.stagedThreadMentions.where((m) => m.uniqueKey != uniqueKey),
      ),
    );
  }

  /// Consumes and clears all staged KB mentions once absorbed by Thread Composer.
  List<KbMentionRef> consumeStagedThreadMentions() {
    final items = state.stagedThreadMentions;
    if (items.isEmpty || _disposed) {
      return items;
    }
    state = state.copyWith(stagedThreadMentions: const <KbMentionRef>[]);
    return items;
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
    final client = _activeClient;
    final owner = offlineCache.hostId;
    await assetCache.hydrate();
    if (!_currentClient(client) || owner != offlineCache.hostId) return null;
    final cachedSha = assetCache.cachedShaForPath(kbId, relPath, hostId: owner);

    if (client == null) {
      if (cachedSha == null) {
        return null;
      }
      final cachedBytes = await assetCache.getBySha256(cachedSha);
      if (!_currentClient(client) || owner != offlineCache.hostId) return null;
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
    if (!_currentClient(client) || owner != offlineCache.hostId) return null;

    if (first.notModified &&
        (cachedSha == null ||
            first.asset.relPath != relPath ||
            first.asset.sha256.toLowerCase() != cachedSha.toLowerCase())) {
      throw StateError('无法确认本地图片是否为最新版本。');
    }
    if (first.notModified && cachedSha != null) {
      final cachedBytes = await assetCache.getBySha256(cachedSha);
      if (!_currentClient(client) || owner != offlineCache.hostId) return null;
      if (cachedBytes != null &&
          cachedBytes.length == first.asset.byteSize &&
          kbSha256Hex(cachedBytes) == cachedSha.toLowerCase()) {
        await assetCache.touchPath(
          hostId: owner,
          kbId: kbId,
          relPath: relPath,
          sha256: cachedSha,
        );
        if (!_currentClient(client) || owner != offlineCache.hostId) {
          return null;
        }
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
      return _downloadAsset(
        owner: owner,
        client: client,
        kbId: kbId,
        relPath: relPath,
      );
    }
    return _downloadAsset(
      owner: owner,
      client: client,
      kbId: kbId,
      relPath: relPath,
      first: first,
    );
  }

  /// The first request can be conditional. A missing or damaged local blob
  /// must take exactly the same verification path on an unconditional retry.
  Future<KbLoadedAsset?> _downloadAsset({
    required HostId? owner,
    required KbRpcClient client,
    required KbId kbId,
    required String relPath,
    KbAssetReadChunkResult? first,
  }) async {
    final buffer = BytesBuilder(copy: false);
    KbAssetSummary? expected;
    while (true) {
      final offset = buffer.length;
      final chunk =
          first ??
          await client.readAssetChunk(
            KbAssetReadChunkParams(
              kbId: kbId,
              relPath: relPath,
              offset: offset,
              maxBytes: KbConstants.assetMaxChunkBytes,
            ),
          );
      first = null;
      if (!_currentClient(client) || owner != offlineCache.hostId) {
        return null;
      }
      final asset = chunk.asset;
      if (chunk.notModified ||
          asset.relPath != relPath ||
          asset.byteSize > 50 * 1024 * 1024 ||
          asset.byteSize < 0 ||
          (expected != null &&
              (expected.byteSize != asset.byteSize ||
                  expected.sha256 != asset.sha256))) {
        throw StateError('图片大小或版本已变化，请重试。');
      }
      expected = asset;
      final piece = base64Decode(chunk.dataBase64);
      final end = offset + piece.length;
      if (chunk.offset != offset ||
          chunk.chunkBytes != piece.length ||
          piece.length > KbConstants.assetMaxChunkBytes ||
          end > asset.byteSize ||
          chunk.hasMore != (end < asset.byteSize) ||
          (chunk.hasMore && (piece.isEmpty || chunk.nextOffset != end))) {
        throw StateError('图片分块不完整，请重试。');
      }
      buffer.add(piece);
      if (!chunk.hasMore) {
        break;
      }
    }
    final assembled = buffer.takeBytes();
    final actual = kbSha256Hex(assembled);
    if (expected.sha256.isEmpty || expected.sha256.toLowerCase() != actual) {
      throw StateError('图片校验失败，请重试。');
    }
    await assetCache.put(
      hostId: owner,
      kbId: kbId,
      relPath: relPath,
      sha256: actual,
      mimeType: expected.mimeType,
      bytes: assembled,
    );
    if (!_currentClient(client) || owner != offlineCache.hostId) {
      return null;
    }
    state = state.copyWith(assetCacheBytes: assetCache.totalBytes);
    return KbLoadedAsset(bytes: assembled, summary: expected, fromCache: false);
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
      if (!_disposed) {
        state = state.copyWith(errorMessage: '请先连接主机后再上传图片资源。');
      }
      return null;
    }
    final owner = offlineCache.hostId;
    final sha256 = kbSha256Hex(bytes);
    final uploadId =
        'up_${ref.read(uuidGeneratorProvider)().replaceAll('-', '')}';
    final totalBytes = bytes.length;
    const chunkCap = KbConstants.assetMaxChunkBytes;

    try {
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
        if (!_currentClient(client) || owner != offlineCache.hostId) {
          return null;
        }
        if (!res.completed ||
            res.uploadId != uploadId ||
            res.bytesReceived != 0) {
          throw StateError('图片未完整上传。');
        }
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
          if (!_currentClient(client) || owner != offlineCache.hostId) {
            return null;
          }
          if (res.completed != isFinal ||
              res.uploadId != uploadId ||
              res.bytesReceived != end) {
            throw StateError('图片未完整上传。');
          }
          if (isFinal) {
            uploaded = res.asset;
          }
          offset = end;
        }
      }

      if (uploaded == null ||
          uploaded.byteSize != bytes.length ||
          uploaded.sha256.toLowerCase() != sha256 ||
          uploaded.relPath.startsWith('/') ||
          uploaded.relPath
              .split('/')
              .any((e) => e.isEmpty || e == '.' || e == '..')) {
        throw StateError('上传后的文件位置或内容不匹配。');
      }
      await assetCache.put(
        hostId: owner,
        kbId: kbId,
        relPath: uploaded.relPath,
        sha256: sha256,
        mimeType: uploaded.mimeType,
        bytes: bytes,
      );
      if (!_currentClient(client) || owner != offlineCache.hostId) {
        return null;
      }
      if (!_disposed) {
        state = state.copyWith(
          assetCacheBytes: assetCache.totalBytes,
          statusMessage: '已上传资源：${uploaded.relPath}',
          clearErrorMessage: true,
        );
      }
      if (state.activeKbId == kbId) {
        unawaited(refreshTree(kbId: kbId));
      }
      return uploaded;
    } catch (err) {
      if (!_currentClient(client)) return null;
      await _handleRpcFailure(err);
      if (!_disposed) {
        state = state.copyWith(errorMessage: '上传资源失败：${describeError(err)}');
      }
      return null;
    }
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
        final updated = params.kb;
        // Review notifications carry a summary without index progress.
        // Keep the active tree, tabs and pending edits intact.
        if (params.kind == KbChangeKind.updated &&
            updated != null &&
            params.indexedNotes == null &&
            params.totalNotes == null &&
            updated.id == params.kbId &&
            updated.hostId == state.hostId &&
            state.kbs.any(
              (kb) => kb.id == updated.id && kb.hostId == updated.hostId,
            )) {
          state = state.copyWith(
            kbs: List<KbSummary>.unmodifiable([
              for (final kb in state.kbs)
                if (kb.id == updated.id && kb.hostId == updated.hostId)
                  sanitizeKbSummaryForMobile(updated)
                else
                  kb,
            ]),
          );
        } else if (params.kind == KbChangeKind.updated && params.kb == null) {
          if (state.activeKbId == params.kbId) {
            unawaited(loadBookmarks(kbId: params.kbId));
          }
        } else {
          unawaited(refreshKbs());
        }
      case KbNoteChangedEvent(:final params):
        unawaited(_handleNoteChanged(params));
      case KbSchemaChangedEvent(:final params):
        if (state.activeKbId == params.kbId) {
          unawaited(_loadTypesBestEffort(params.kbId));
          unawaited(loadViews(kbId: params.kbId));
          unawaited(loadTemplates(kbId: params.kbId));
        }
    }
  }

  Future<void> _handleNoteChanged(KbNoteChangedParams params) async {
    final client = _activeClient;
    final previousPath = params.previousRelPath;
    final moved = previousPath != null && previousPath != params.relPath;
    if (state.activeKbId == params.kbId) {
      if (moved) unawaited(loadBookmarks(kbId: params.kbId));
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
          _removeTab(existing.key);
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

    // A rollback can move a path-based note back without raising its revision.
    final movedTab = moved ? state.findTab(params.kbId, previousPath) : null;
    if (moved && movedTab?.isDirty != true) {
      await offlineCache.removeCachedNote(params.kbId, previousPath);
      if (_disposed || !identical(client, _activeClient)) return;
    }
    final matched = movedTab ?? state.findTab(params.kbId, params.relPath);
    if (matched == null) {
      return;
    }

    // Suppress own-echo notifications from our in-flight or just-completed
    // saves / renames / offline draft flushes so a stale "remote update" banner
    // never flashes immediately after our own write succeeds.
    final lastOwnRev = _lastOwnWrittenRevision[matched.key];
    if (movedTab == null) {
      if (params.revision <= matched.baseRevision) return;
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
    if (client == null) {
      return;
    }
    try {
      final read = await client.readNote(
        KbNoteReadParams(kbId: params.kbId, relPath: params.relPath),
      );
      if (_disposed || !identical(client, _activeClient)) return;
      await offlineCache.cacheNote(params.kbId, read.note);
      if (_disposed || !identical(client, _activeClient)) {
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
          if (t.key == oldKey) refreshed else if (t.key != refreshed.key) t,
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

  void _upsertTab(
    KbOpenTab tab, {
    required bool activate,
    bool bodyOnly = false,
  }) {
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
      bodyOnly:
          bodyOnly && !activate && replaced && state.activeTabKey == tab.key,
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

/// Observe navigation, title, save state, conflicts and metadata. Body text
/// is rendered directly by the editor. Actions still read the latest state.
extension KbWorkspaceWatch on WidgetRef {
  KbState watchKbPanels() {
    watch(kbProvider.select((state) => state._panelVersion ?? state));
    return read(kbProvider);
  }
}
