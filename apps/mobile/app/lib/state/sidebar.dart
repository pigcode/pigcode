import 'dart:async';
import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import '../core/image_attachment_picker.dart';
import 'providers.dart';

/// Computes a displayable unread count badge for a [ThreadSummary].
int threadUnreadCount(ThreadSummary thread) {
  if (!thread.unread) {
    return 0;
  }
  final diff = thread.latestSeq - thread.readSeq;
  return max(1, diff);
}

/// Threads grouped beneath their owning [ProjectSummary].
final class ProjectThreadGroup {
  const ProjectThreadGroup({required this.project, required this.threads});

  final ProjectSummary project;
  final List<ThreadSummary> threads;
}

/// Immutable state for the Mobile project & thread sidebar.
final class SidebarState {
  const SidebarState({
    this.hostId,
    this.projects = const <ProjectSummary>[],
    this.threads = const <ThreadSummary>[],
    this.draftOptions,
    this.agentRevision = 0,
    this.isLoading = false,
    this.isLoadingDraftOptions = false,
    this.isCreatingThread = false,
    this.showArchived = false,
    this.pinnedOnly = false,
    this.selectedProjectId,
    this.errorMessage,
  });

  final HostId? hostId;
  final List<ProjectSummary> projects;
  final List<ThreadSummary> threads;
  final ThreadDraftOptionsResult? draftOptions;
  final int agentRevision;
  final bool isLoading;
  final bool isLoadingDraftOptions;
  final bool isCreatingThread;
  final bool showArchived;
  final bool pinnedOnly;
  final ProjectId? selectedProjectId;
  final String? errorMessage;

  /// Active (non-archived) projects visible for grouping & new-thread creation.
  List<ProjectSummary> get activeProjects => projects
      .where((project) => project.archivedAt == null)
      .toList(growable: false);

  /// Filtered and deterministically sorted threads matching active filter chips.
  List<ThreadSummary> get visibleThreads {
    final filtered = threads
        .where((thread) {
          if (!showArchived && thread.archived) {
            return false;
          }
          if (pinnedOnly && !thread.pinned) {
            return false;
          }
          if (selectedProjectId != null &&
              thread.projectId != selectedProjectId) {
            return false;
          }
          return true;
        })
        .toList(growable: false);
    filtered.sort(_compareThreads);
    return filtered;
  }

  /// Threads grouped by project (strictly omitting any host filesystem paths).
  List<ProjectThreadGroup> get groupedThreads => groupedThreadsExcluding(null);

  /// Threads grouped by project while excluding threads matched by [exclude]
  /// (e.g. Bot home/side-task/routine threads which belong in the Bots tab).
  List<ProjectThreadGroup> groupedThreadsExcluding(
    bool Function(ThreadId threadId)? exclude,
  ) {
    final byProject = <ProjectId, List<ThreadSummary>>{};
    for (final thread in visibleThreads) {
      if (exclude != null && exclude(thread.id)) {
        continue;
      }
      byProject
          .putIfAbsent(thread.projectId, () => <ThreadSummary>[])
          .add(thread);
    }

    final groups = <ProjectThreadGroup>[];
    final seenProjectIds = <ProjectId>{};
    for (final project in projects) {
      if (selectedProjectId != null && project.id != selectedProjectId) {
        continue;
      }
      if (project.archivedAt != null && !byProject.containsKey(project.id)) {
        continue;
      }
      seenProjectIds.add(project.id);
      final items = byProject[project.id] ?? const <ThreadSummary>[];
      groups.add(
        ProjectThreadGroup(
          project: project,
          threads: List<ThreadSummary>.unmodifiable(items),
        ),
      );
    }

    for (final entry in byProject.entries) {
      if (seenProjectIds.contains(entry.key)) {
        continue;
      }
      groups.add(
        ProjectThreadGroup(
          project: ProjectSummary(id: entry.key, name: '未分类项目', createdAt: ''),
          threads: List<ThreadSummary>.unmodifiable(entry.value),
        ),
      );
    }
    return groups;
  }

  /// Total number of unread non-archived threads.
  int get totalUnreadThreads =>
      threads.where((thread) => !thread.archived && thread.unread).length;

  /// Total number of unread non-archived threads excluding those matched by [exclude].
  int unreadThreadCountExcluding(bool Function(ThreadId threadId) exclude) =>
      threads
          .where(
            (thread) =>
                !thread.archived && thread.unread && !exclude(thread.id),
          )
          .length;

  ThreadSummary? findThread(ThreadId threadId) {
    for (final thread in threads) {
      if (thread.id == threadId) {
        return thread;
      }
    }
    return null;
  }

  ProjectSummary? findProject(ProjectId projectId) {
    for (final project in projects) {
      if (project.id == projectId) {
        return project;
      }
    }
    return null;
  }

  /// Resolves a configured [AgentInstanceOption] from passively loaded
  /// `thread.draftOptions`, matching by [instanceId] first.
  AgentInstanceOption? findAgentInstance(String? instanceId) {
    final instances = draftOptions?.instances;
    if (instances == null || instances.isEmpty || instanceId == null) {
      return null;
    }
    for (final instance in instances) {
      if (instance.id == instanceId) {
        return instance;
      }
    }
    return null;
  }

  /// Whether the connected Host exposes more than one configured Agent instance.
  bool get hasMultipleAgentInstances =>
      (draftOptions?.instances.length ?? 0) > 1;

  SidebarState copyWith({
    HostId? hostId,
    bool clearHostId = false,
    List<ProjectSummary>? projects,
    List<ThreadSummary>? threads,
    ThreadDraftOptionsResult? draftOptions,
    int? agentRevision,
    bool clearDraftOptions = false,
    bool? isLoading,
    bool? isLoadingDraftOptions,
    bool? isCreatingThread,
    bool? showArchived,
    bool? pinnedOnly,
    ProjectId? selectedProjectId,
    bool clearSelectedProjectId = false,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return SidebarState(
      hostId: clearHostId ? null : (hostId ?? this.hostId),
      projects: projects ?? this.projects,
      threads: threads ?? this.threads,
      agentRevision: agentRevision ?? this.agentRevision,
      draftOptions: clearDraftOptions
          ? null
          : (draftOptions ?? this.draftOptions),
      isLoading: isLoading ?? this.isLoading,
      isLoadingDraftOptions:
          isLoadingDraftOptions ?? this.isLoadingDraftOptions,
      isCreatingThread: isCreatingThread ?? this.isCreatingThread,
      showArchived: showArchived ?? this.showArchived,
      pinnedOnly: pinnedOnly ?? this.pinnedOnly,
      selectedProjectId: clearSelectedProjectId
          ? null
          : (selectedProjectId ?? this.selectedProjectId),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

int _compareThreads(ThreadSummary a, ThreadSummary b) {
  if (a.pinned != b.pinned) {
    return a.pinned ? -1 : 1;
  }
  final byUpdated = b.updatedAt.compareTo(a.updatedAt);
  if (byUpdated != 0) {
    return byUpdated;
  }
  return a.id.compareTo(b.id);
}

/// Delta notifications can overtake a slow page, including on the same RPC
/// session. Keep the last change to each item until both lists are ready.
final class _SidebarRefresh {
  final token = RpcCancelToken();
  final projects = <ProjectId, ProjectSummary?>{};
  final threads = <ThreadId, ThreadSummary>{};
}

Future<Map<String, T>> _loadPages<T>(
  String Function(T item) id,
  Future<(List<T>, String?)> Function(String? cursor) fetch,
) async {
  final result = <String, T>{};
  final visited = <String>{};
  String? cursor;
  while (true) {
    final (items, next) = await fetch(cursor);
    for (final item in items) {
      result.putIfAbsent(id(item), () => item);
    }
    if (next == null || next.isEmpty) return result;
    if (items.isEmpty || !visited.add(next)) {
      throw const RpcClientException(
        RpcClientErrorCode.protocolError,
        '主机返回了无效的分页位置，请刷新重试。',
      );
    }
    cursor = next;
  }
}

/// Riverpod notifier loading projects, threads, draft options, and real-time
/// `project.changed` / `thread.changed` updates for the active Host.
final class SidebarNotifier extends Notifier<SidebarState> {
  StreamSubscription<HostNotification>? _eventsSub;
  RpcCancelToken? _passiveDraftToken;
  _SidebarRefresh? _refresh;
  int _boundSessionId = 0;
  int _refreshGeneration = 0;
  bool _disposed = false;

  @override
  SidebarState build() {
    _disposed = false;

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        _cancelPassiveDraftFetch();
        unawaited(_detachEvents());
        state = SidebarState(
          hostId: next.activeHostId,
          showArchived: state.showArchived,
          pinnedOnly: state.pinnedOnly,
        );
      }
      if (next.isReady && next.rpcSessionId != _boundSessionId) {
        _attachAndRefresh(next);
      } else if (!next.isReady && _boundSessionId != 0) {
        _cancelPassiveDraftFetch();
        unawaited(_detachEvents());
        state = state.copyWith(
          isLoading: false,
          isLoadingDraftOptions: false,
          isCreatingThread: false,
        );
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _cancelPassiveDraftFetch();
      unawaited(_detachEvents());
    });

    final currentConnection = ref.read(connectionProvider);
    if (currentConnection.isReady) {
      Future<void>.microtask(() {
        if (!_disposed) {
          _attachAndRefresh(ref.read(connectionProvider));
        }
      });
    }

    return SidebarState(hostId: currentConnection.activeHostId);
  }

  void _attachAndRefresh(HostConnectionState connection) {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null || !connection.isReady) {
      return;
    }
    final sessionId = connection.rpcSessionId;
    _boundSessionId = sessionId;
    unawaited(_eventsSub?.cancel());
    _eventsSub = rpc.events.listen((notification) {
      if (_disposed || _boundSessionId != sessionId) {
        return;
      }
      _handleNotification(notification);
    });
    unawaited(refresh());
  }

  Future<void> _detachEvents() async {
    _refreshGeneration += 1;
    _refresh?.token.cancel();
    _refresh = null;
    _boundSessionId = 0;
    final sub = _eventsSub;
    _eventsSub = null;
    if (sub != null) {
      await sub.cancel();
    }
  }

  void _cancelPassiveDraftFetch() {
    _passiveDraftToken?.cancel('superseded');
    _passiveDraftToken = null;
  }

  /// Passively loads `thread.draftOptions` without blocking or failing sidebar
  /// refresh, so instance names & accent colors are immediately available.
  Future<void> _refreshDraftOptionsBestEffort(
    PigcodeRpcClient rpc,
    int generation, {
    required HostId hostId,
  }) async {
    _cancelPassiveDraftFetch();
    final cancelToken = RpcCancelToken();
    _passiveDraftToken = cancelToken;
    try {
      final options = await rpc.threadDraftOptions(cancelToken: cancelToken);
      if (_disposed ||
          !identical(_passiveDraftToken, cancelToken) ||
          generation != _refreshGeneration ||
          state.hostId != hostId) {
        return;
      }
      state = state.copyWith(draftOptions: options);
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        await _handleRpcFailure(err, requestHostId: hostId);
      }
    } catch (_) {
      // Best-effort metadata hydration; sidebar projects/threads stay intact.
    } finally {
      if (identical(_passiveDraftToken, cancelToken)) {
        _passiveDraftToken = null;
      }
    }
  }

  /// Loads projects (`project.list`) and threads (`thread.list`) from the Host,
  /// and passively hydrates `thread.draftOptions` for instance accent badges.
  Future<void> refresh() async {
    if (_disposed) return;
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final hostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null || hostId == null) {
      return;
    }

    final generation = ++_refreshGeneration;
    _refresh?.token.cancel();
    final refresh = _refresh = _SidebarRefresh();
    final archived = state.showArchived;
    state = state.copyWith(
      hostId: hostId,
      isLoading: true,
      clearErrorMessage: true,
    );

    unawaited(_refreshDraftOptionsBestEffort(rpc, generation, hostId: hostId));

    try {
      final results = await Future.wait<Object>([
        _loadPages<ProjectSummary>((item) => item.id, (cursor) async {
          final page = await rpc.projectList(
            params: ProjectListParams(cursor: cursor, limit: 100),
            cancelToken: refresh.token,
          );
          return (page.projects, page.nextCursor);
        }),
        _loadPages<ThreadSummary>((item) => item.id, (cursor) async {
          final page = await rpc.threadList(
            params: ThreadListParams(
              cursor: cursor,
              limit: 100,
              includeArchived: archived,
            ),
            cancelToken: refresh.token,
          );
          return (page.threads, page.nextCursor);
        }),
      ], eagerError: true);
      if (_disposed ||
          generation != _refreshGeneration ||
          state.hostId != hostId) {
        return;
      }
      final projectMap = results[0] as Map<ProjectId, ProjectSummary>;
      for (final entry in refresh.projects.entries) {
        final updated = entry.value;
        if (updated == null) {
          projectMap.remove(entry.key);
        } else {
          projectMap[entry.key] = updated;
        }
      }
      final threadMap = results[1] as Map<ThreadId, ThreadSummary>;
      threadMap.addAll(refresh.threads);
      final projects = projectMap.values;
      final threads = threadMap.values.toList()..sort(_compareThreads);

      final selectedProjectId =
          state.selectedProjectId != null &&
              projects.any((p) => p.id == state.selectedProjectId)
          ? state.selectedProjectId
          : null;

      state = state.copyWith(
        hostId: hostId,
        projects: List<ProjectSummary>.unmodifiable(projects),
        threads: List<ThreadSummary>.unmodifiable(threads),
        selectedProjectId: selectedProjectId,
        clearSelectedProjectId: selectedProjectId == null,
        isLoading: false,
        clearErrorMessage: true,
      );
      final pendingThreadIds = <ThreadId>[
        for (final thread in threads)
          if (thread.pendingKind != null ||
              thread.status == ThreadStatus.waitingApproval)
            thread.id,
      ];
      if (pendingThreadIds.isNotEmpty) {
        unawaited(
          ref
              .read(approvalProvider.notifier)
              .hydratePendingForThreads(pendingThreadIds),
        );
      }
    } catch (err) {
      if (_disposed ||
          generation != _refreshGeneration ||
          state.hostId != hostId) {
        return;
      }
      await _handleRpcFailure(err, requestHostId: hostId);
      if (!_disposed &&
          generation == _refreshGeneration &&
          state.hostId == hostId) {
        state = state.copyWith(
          isLoading: false,
          errorMessage: describeError(err),
        );
      }
    } finally {
      refresh.token.cancel();
      if (identical(refresh, _refresh)) _refresh = null;
    }
  }

  /// Toggles archived-thread visibility and refreshes threads from the Host.
  Future<void> setShowArchived(bool showArchived) async {
    if (state.showArchived == showArchived) {
      return;
    }
    state = state.copyWith(showArchived: showArchived);
    await refresh();
  }

  /// Toggles the pinned-only thread filter.
  void setPinnedOnly(bool pinnedOnly) {
    if (state.pinnedOnly == pinnedOnly) {
      return;
    }
    state = state.copyWith(pinnedOnly: pinnedOnly);
  }

  /// Selects a single project filter, or `null` for all projects.
  void selectProjectFilter(ProjectId? projectId) {
    state = state.copyWith(
      selectedProjectId: projectId,
      clearSelectedProjectId: projectId == null,
    );
  }

  /// Toggles a thread's `pinned` flag via `thread.update`.
  Future<ThreadSummary?> togglePin(ThreadSummary thread) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (rpc == null || requestHostId == null) {
      return null;
    }
    try {
      final result = await rpc.threadUpdate(
        ThreadUpdateParams(threadId: thread.id, pinned: !thread.pinned),
      );
      if (_disposed || state.hostId != requestHostId) {
        return result.thread;
      }
      _upsertThread(result.thread);
      return result.thread;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Toggles a thread's `archived` flag via `thread.update`.
  Future<ThreadSummary?> toggleArchive(ThreadSummary thread) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (rpc == null || requestHostId == null) {
      return null;
    }
    try {
      final result = await rpc.threadUpdate(
        ThreadUpdateParams(threadId: thread.id, archived: !thread.archived),
      );
      if (_disposed || state.hostId != requestHostId) {
        return result.thread;
      }
      _upsertThread(result.thread);
      return result.thread;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Fetches available Agent instances and models via `thread.draftOptions`.
  Future<ThreadDraftOptionsResult?> loadDraftOptions({
    ProjectId? projectId,
  }) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (rpc == null || requestHostId == null) {
      return null;
    }
    if (!_disposed) {
      state = state.copyWith(
        isLoadingDraftOptions: true,
        clearErrorMessage: true,
      );
    }
    try {
      final options = await rpc.threadDraftOptions(
        params: projectId == null
            ? null
            : ThreadDraftOptionsParams(projectId: projectId),
      );
      if (_disposed ||
          state.hostId != requestHostId ||
          ref.read(connectionProvider).activeHostId != requestHostId) {
        return null;
      }
      state = state.copyWith(
        draftOptions: projectId == null ? options : state.draftOptions,
        isLoadingDraftOptions: false,
      );
      return options;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
        state = state.copyWith(
          isLoadingDraftOptions: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Uploads a staged image attachment via `attachment.upload` before creating
  /// a new thread (enforcing the 5 MiB Mobile raw byte limit).
  Future<ImageAttachmentRef> uploadAttachment({
    required Uint8List bytes,
    required String fileName,
    String? mimeType,
  }) async {
    final sizeError = validateMobileImageSize(bytes.length);
    if (sizeError != null) {
      throw FormatException(sizeError);
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null) {
      throw StateError('当前未连接到主机，无法上传图片。');
    }
    final result = await rpc.attachmentUpload(
      AttachmentUploadParams(
        dataBase64: base64Encode(bytes),
        fileName: fileName,
        mimeType: mimeType,
      ),
    );
    return result.attachment;
  }

  /// Creates a new thread via `thread.create` with an idempotent UUID `commandId`.
  Future<ThreadCreateResult?> createThread({
    required ProjectId projectId,
    required String instanceId,
    String? modelId,
    String? effort,
    required PermissionMode permissionMode,
    required bool planMode,
    required String text,
    List<KbTurnRef> kbRefs = const [],
    List<AttachmentId> attachmentIds = const <AttachmentId>[],
  }) async {
    final trimmed = text.trim();
    if (_disposed ||
        state.isCreatingThread ||
        (trimmed.isEmpty && attachmentIds.isEmpty && kbRefs.isEmpty)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (rpc == null || requestHostId == null) {
      return null;
    }

    bool current() =>
        !_disposed &&
        state.hostId == requestHostId &&
        identical(ref.read(connectionProvider.notifier).rpcClient, rpc);
    state = state.copyWith(isCreatingThread: true, clearErrorMessage: true);
    try {
      final commandId = ref.read(uuidGeneratorProvider)();
      final result = await rpc.threadCreate(
        ThreadCreateParams(
          kbRefs: kbRefs,
          attachmentIds: attachmentIds,
          commandId: commandId,
          projectId: projectId,
          instanceId: instanceId,
          modelId: modelId,
          effort: normalizeEffortValue(effort),
          permissionMode: permissionMode,
          planMode: planMode,
          text: trimmed,
        ),
      );
      if (!current()) return null;
      _upsertThread(result.thread);
      state = state.copyWith(isCreatingThread: false);
      return result;
    } catch (err) {
      if (!current()) return null;
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (current()) {
        state = state.copyWith(
          isCreatingThread: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Updates an existing thread locally (e.g. after `readSeq` update in thread view).
  void upsertThreadLocal(ThreadSummary thread) {
    if (!_disposed && (state.hostId == null || state.hostId == thread.hostId)) {
      _upsertThread(thread);
    }
  }

  void _handleNotification(HostNotification notification) {
    if (_disposed) {
      return;
    }
    switch (notification) {
      case CapabilitiesChangedNotification(:final params):
        if (params.kind == CapabilityChangeKind.agents) {
          final host = state.hostId;
          final rpc = ref.read(connectionProvider.notifier).rpcClient;
          state = state.copyWith(agentRevision: state.agentRevision + 1);
          if (params.projectId == null && host != null && rpc != null) {
            unawaited(
              _refreshDraftOptionsBestEffort(
                rpc,
                _refreshGeneration,
                hostId: host,
              ),
            );
          }
        }
      case ProjectChangedNotification(:final params):
        _refresh?.projects[params.project.id] = params.removed == true
            ? null
            : params.project;
        final next = state.projects
            .where((project) => project.id != params.project.id)
            .toList();
        if (params.removed != true) {
          next.add(params.project);
        }
        state = state.copyWith(
          projects: List<ProjectSummary>.unmodifiable(next),
        );
      case ThreadChangedNotification(:final params):
        _upsertThread(params.thread);
      case ThreadEventNotification() ||
          ThreadDeltaNotification() ||
          RequestPendingNotification() ||
          RequestResolvedNotification() ||
          TerminalOutputHostNotification() ||
          TerminalExitHostNotification() ||
          UnknownHostNotification():
        break;
    }
  }

  void _upsertThread(ThreadSummary thread) {
    if (state.hostId != null && thread.hostId != state.hostId) return;
    _refresh?.threads[thread.id] = thread;
    final next = <ThreadSummary>[
      for (final existing in state.threads)
        if (existing.id != thread.id) existing,
      thread,
    ]..sort(_compareThreads);
    state = state.copyWith(threads: List<ThreadSummary>.unmodifiable(next));
  }

  Future<void> _handleRpcFailure(Object err, {HostId? requestHostId}) async {
    if (err is RpcRemoteException && err.code == ErrorCode.deviceRevoked) {
      final hostId = requestHostId ?? ref.read(connectionProvider).activeHostId;
      if (hostId != null) {
        await ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId);
      }
    }
  }
}

/// Global Riverpod provider for the active Host's project and thread list.
final NotifierProvider<SidebarNotifier, SidebarState> sidebarProvider =
    NotifierProvider<SidebarNotifier, SidebarState>(SidebarNotifier.new);
