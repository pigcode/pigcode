import 'dart:async';
import 'dart:math';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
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
  List<ProjectThreadGroup> get groupedThreads {
    final byProject = <ProjectId, List<ThreadSummary>>{};
    for (final thread in visibleThreads) {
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

  SidebarState copyWith({
    HostId? hostId,
    bool clearHostId = false,
    List<ProjectSummary>? projects,
    List<ThreadSummary>? threads,
    ThreadDraftOptionsResult? draftOptions,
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

/// Riverpod notifier loading projects, threads, draft options, and real-time
/// `project.changed` / `thread.changed` updates for the active Host.
final class SidebarNotifier extends Notifier<SidebarState> {
  StreamSubscription<HostNotification>? _eventsSub;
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
        _refreshGeneration += 1;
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
        unawaited(_detachEvents());
      }
    });

    ref.onDispose(() {
      _disposed = true;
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
    _boundSessionId = 0;
    final sub = _eventsSub;
    _eventsSub = null;
    if (sub != null) {
      await sub.cancel();
    }
  }

  /// Loads projects (`project.list`) and threads (`thread.list`) from the Host.
  Future<void> refresh() async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final hostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null || hostId == null) {
      return;
    }

    final generation = ++_refreshGeneration;
    if (!_disposed) {
      state = state.copyWith(
        hostId: hostId,
        isLoading: true,
        clearErrorMessage: true,
      );
    }

    try {
      final results = await Future.wait<Object>(<Future<Object>>[
        _fetchAllProjects(rpc),
        _fetchAllThreads(rpc, includeArchived: state.showArchived),
      ]);
      if (_disposed ||
          generation != _refreshGeneration ||
          state.hostId != hostId) {
        return;
      }
      final projects = results[0] as List<ProjectSummary>;
      final threads = results[1] as List<ThreadSummary>;
      threads.sort(_compareThreads);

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
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: hostId);
      if (!_disposed &&
          generation == _refreshGeneration &&
          state.hostId == hostId) {
        state = state.copyWith(
          isLoading: false,
          errorMessage: describeError(err),
        );
      }
    }
  }

  Future<List<ProjectSummary>> _fetchAllProjects(PigcodeRpcClient rpc) async {
    final collected = <ProjectSummary>[];
    String? cursor;
    for (var page = 0; page < 10; page++) {
      final res = await rpc.projectList(
        params: ProjectListParams(cursor: cursor, limit: 100),
      );
      collected.addAll(res.projects);
      if (res.nextCursor == null || res.nextCursor!.isEmpty) {
        break;
      }
      cursor = res.nextCursor;
    }
    return collected;
  }

  Future<List<ThreadSummary>> _fetchAllThreads(
    PigcodeRpcClient rpc, {
    required bool includeArchived,
  }) async {
    final collected = <ThreadSummary>[];
    String? cursor;
    for (var page = 0; page < 10; page++) {
      final res = await rpc.threadList(
        params: ThreadListParams(
          includeArchived: includeArchived,
          cursor: cursor,
          limit: 100,
        ),
      );
      collected.addAll(res.threads);
      if (res.nextCursor == null || res.nextCursor!.isEmpty) {
        break;
      }
      cursor = res.nextCursor;
    }
    return collected;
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
  Future<ThreadDraftOptionsResult?> loadDraftOptions() async {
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
      final options = await rpc.threadDraftOptions();
      if (_disposed || state.hostId != requestHostId) {
        return options;
      }
      state = state.copyWith(
        draftOptions: options,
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

  /// Creates a new thread via `thread.create` with an idempotent UUID `commandId`.
  Future<ThreadCreateResult?> createThread({
    required ProjectId projectId,
    required String instanceId,
    String? modelId,
    String? effort,
    required PermissionMode permissionMode,
    required bool planMode,
    required String text,
  }) async {
    final trimmed = text.trim();
    if (trimmed.isEmpty) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    if (rpc == null || requestHostId == null) {
      return null;
    }

    if (!_disposed) {
      state = state.copyWith(isCreatingThread: true, clearErrorMessage: true);
    }
    try {
      final commandId = ref.read(uuidGeneratorProvider)();
      final result = await rpc.threadCreate(
        ThreadCreateParams(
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
      if (_disposed || state.hostId != requestHostId) {
        return result;
      }
      _upsertThread(result.thread);
      state = state.copyWith(isCreatingThread: false);
      return result;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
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
      case ProjectChangedNotification(:final params):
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
          UnknownHostNotification():
        break;
    }
  }

  void _upsertThread(ThreadSummary thread) {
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
