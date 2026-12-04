import 'dart:convert';

import 'package:pigcode_transport/pigcode_transport.dart';

import '../../state/thread.dart';

/// Turn lifecycle status matching `pigcode-electron`'s `TurnStatus`.
enum TimelineTurnStatus {
  queued,
  running,
  waiting,
  completed,
  failed,
  interrupted,
}

/// Tool display family matching `pigcode-electron`'s `TimelineToolKind`.
enum TimelineToolKind {
  read,
  search,
  fetch,
  edit,
  command,
  browser,
  mcp,
  skill,
  task,
  plan,
  ask,
  other,
}

/// Summary group bucket for consecutive collapsible tool calls.
enum TimelineSummaryCategory { explore, run, change }

const Set<String> _readOnlySessionTools = <String>{
  'thread_read',
  'readsession',
  'read_session',
  'listsessions',
  'list_sessions',
};

const Set<String> _sessionWriteTools = <String>{
  'sendtosession',
  'send_to_session',
  'waitsessions',
  'wait_sessions',
};

const Set<String> _hiddenTools = <String>{
  'todowrite',
  'todoread',
  'enterplanmode',
};

/// Splits an MCP tool name `mcp__server__tool` into `(server, tool)`.
({String server, String tool})? timelineMcpIdentity(String? name) {
  final parts = (name ?? '').trim().split('__');
  if (parts.length < 3 || parts.first != 'mcp' || parts[1].isEmpty) {
    return null;
  }
  return (server: parts[1], tool: parts.skip(2).join('__'));
}

String _sessionToolBase(String? toolName) {
  final raw = (toolName ?? '').trim();
  final mcp = timelineMcpIdentity(raw);
  final base = mcp?.tool ?? raw;
  return base.trim().toLowerCase().replaceAll(RegExp(r'[\s-]+'), '_');
}

bool _isReadOnlySessionTool(String? toolName) =>
    _readOnlySessionTools.contains(_sessionToolBase(toolName));

bool _isSessionWriteTool(String? toolName) =>
    _sessionWriteTools.contains(_sessionToolBase(toolName));

bool _isHiddenToolName(String? toolName) {
  final normalized = (toolName ?? '').trim().toLowerCase().replaceAll(
    RegExp(r'[\s_-]+'),
    '',
  );
  return _hiddenTools.contains(normalized);
}

/// Classifies a tool name into its display family (aligned with `timeline_work.dart`).
TimelineToolKind timelineToolKindForName(String? toolName) {
  final raw = (toolName ?? '').trim();
  final name = raw.toLowerCase();
  final parts = name.split('__');
  final isMcp =
      parts.length >= 3 && parts.first == 'mcp' && parts[1].isNotEmpty;
  final action = isMcp ? parts.skip(2).join('__') : name;
  if (action.startsWith('browser_') && action.length > 'browser_'.length) {
    return TimelineToolKind.browser;
  }
  if (_isReadOnlySessionTool(raw)) {
    return TimelineToolKind.search;
  }
  if (_isSessionWriteTool(raw)) {
    return TimelineToolKind.task;
  }
  if (isMcp) {
    return TimelineToolKind.mcp;
  }
  return switch (name) {
    'read' ||
    'read_file' ||
    'view' ||
    'cat' ||
    'head' ||
    'notebookread' => TimelineToolKind.read,
    'glob' ||
    'grep' ||
    'ls' ||
    'list' ||
    'find' ||
    'search' ||
    'websearch' ||
    'web_search' ||
    'toolsearch' ||
    'localtoolsearch' ||
    'lsp' => TimelineToolKind.search,
    'webfetch' || 'web_fetch' || 'fetch' => TimelineToolKind.fetch,
    'write' ||
    'write_file' ||
    'create_file' ||
    'edit' ||
    'multiedit' ||
    'notebookedit' ||
    'applypatch' ||
    'apply_patch' ||
    'patch' ||
    'str_replace_based_edit_tool' => TimelineToolKind.edit,
    'bash' ||
    'shell' ||
    'exec' ||
    'exec_command' ||
    'local_shell' ||
    'run_command' ||
    'terminal' => TimelineToolKind.command,
    'skill' => TimelineToolKind.skill,
    'task' ||
    'taskoutput' ||
    'bashoutput' ||
    'taskstop' ||
    'killshell' ||
    'killbash' => TimelineToolKind.task,
    'exitplanmode' || 'switch_mode' => TimelineToolKind.plan,
    'askuserquestion' => TimelineToolKind.ask,
    _ => TimelineToolKind.other,
  };
}

/// Layer-1 work item belonging to a [TimelineTurn].
sealed class TurnWorkItem {
  const TurnWorkItem({required this.seq, required this.key});

  final int seq;
  final String key;
}

/// Intermediate assistant narration paragraph retained inside `turn.work`.
final class TurnWorkMessage extends TurnWorkItem {
  const TurnWorkMessage({
    required super.seq,
    required super.key,
    required this.text,
    required this.createdAt,
  });

  final String text;
  final String createdAt;
}

/// Reasoning block (persisted or live streaming). Joins summary groups without
/// adding to tool counts.
final class TurnWorkReasoning extends TurnWorkItem {
  const TurnWorkReasoning({
    required super.seq,
    required super.key,
    required this.text,
    this.streaming = false,
  });

  final String text;
  final bool streaming;
}

/// Execution status of a [TurnWorkTool] item.
enum TurnToolStatus { running, completed, failed, stopped }

/// Merged `tool-started` + `tool-completed` work item.
final class TurnWorkTool extends TurnWorkItem {
  const TurnWorkTool({
    required super.seq,
    required super.key,
    required this.toolId,
    required this.toolName,
    required this.kind,
    this.summary,
    this.input,
    this.output,
    this.liveOutput,
    this.status = TurnToolStatus.running,
    this.pendingApproval = false,
  });

  final String toolId;
  final String toolName;
  final TimelineToolKind kind;
  final String? summary;
  final Object? input;
  final String? output;
  final String? liveOutput;
  final TurnToolStatus status;
  final bool pendingApproval;

  bool get isRunning => status == TurnToolStatus.running;
  bool get isError => status == TurnToolStatus.failed;
  bool get isStopped => status == TurnToolStatus.stopped;
  bool get isCompleted =>
      status == TurnToolStatus.completed || status == TurnToolStatus.failed;

  TurnWorkTool copyWith({
    String? summary,
    Object? input,
    String? output,
    String? liveOutput,
    TurnToolStatus? status,
    bool? pendingApproval,
  }) {
    return TurnWorkTool(
      seq: seq,
      key: key,
      toolId: toolId,
      toolName: toolName,
      kind: kind,
      summary: summary ?? this.summary,
      input: input ?? this.input,
      output: output ?? this.output,
      liveOutput: liveOutput ?? this.liveOutput,
      status: status ?? this.status,
      pendingApproval: pendingApproval ?? this.pendingApproval,
    );
  }
}

/// Subagent invocation boundary item (never absorbed into a summary group).
final class TurnWorkSubagent extends TurnWorkItem {
  const TurnWorkSubagent({
    required super.seq,
    required super.key,
    required this.toolId,
    this.name,
    this.prompt,
    this.summary,
    this.completed = false,
    this.isError = false,
    this.interrupted = false,
  });

  final String toolId;
  final String? name;
  final String? prompt;
  final String? summary;
  final bool completed;
  final bool isError;
  final bool interrupted;
}

/// Interactive question history marker (boundary item).
final class TurnWorkQuestion extends TurnWorkItem {
  const TurnWorkQuestion({
    required super.seq,
    required super.key,
    required this.requestId,
    required this.questionCount,
    required this.answered,
  });

  final RequestId requestId;
  final int questionCount;
  final bool answered;
}

/// Plan steps snapshot (boundary item).
final class TurnWorkPlan extends TurnWorkItem {
  const TurnWorkPlan({
    required super.seq,
    required super.key,
    required this.steps,
  });

  final List<PlanStep> steps;
}

/// Notice rendered outside `turn.work` so it stays visible even when collapsed.
final class TurnNoticeItem {
  const TurnNoticeItem({
    required this.seq,
    required this.level,
    required this.message,
  });

  final int seq;
  final NoticeLevel level;
  final String message;
}

/// Manual checkpoint marker (baseline/final checkpoints are excluded).
final class TurnCheckpointItem {
  const TurnCheckpointItem({
    required this.seq,
    required this.checkpointId,
    required this.phase,
    this.label,
  });

  final int seq;
  final CheckpointId checkpointId;
  final CheckpointPhase phase;
  final String? label;
}

/// Layer-1 Turn unit aggregating a user prompt, collapsible work process,
/// final answer, notices, manual checkpoints, and terminal status.
final class TimelineTurn {
  const TimelineTurn({
    required this.key,
    this.runId,
    required this.firstSeq,
    this.userSeq,
    this.userText,
    this.userAttachments = const <ImageAttachmentRef>[],
    this.userAt,
    required this.status,
    this.startedAt,
    this.endedAt,
    this.work = const <TurnWorkItem>[],
    this.answer,
    this.answerSeq,
    this.answerAt,
    this.notices = const <TurnNoticeItem>[],
    this.manualCheckpoints = const <TurnCheckpointItem>[],
    this.error,
    this.interruptedReason,
    this.hasPendingRequest = false,
    this.streamingText,
  });

  final String key;
  final RunId? runId;
  final int firstSeq;
  final int? userSeq;
  final String? userText;
  final List<ImageAttachmentRef> userAttachments;
  final String? userAt;
  final TimelineTurnStatus status;
  final String? startedAt;
  final String? endedAt;
  final List<TurnWorkItem> work;
  final String? answer;
  final int? answerSeq;
  final String? answerAt;
  final List<TurnNoticeItem> notices;
  final List<TurnCheckpointItem> manualCheckpoints;
  final String? error;
  final String? interruptedReason;
  final bool hasPendingRequest;
  final String? streamingText;

  bool get isEnded =>
      status == TimelineTurnStatus.completed ||
      status == TimelineTurnStatus.failed ||
      status == TimelineTurnStatus.interrupted;

  /// Completed turns with a final answer collapse their work area by default.
  bool get defaultFolded =>
      status == TimelineTurnStatus.completed &&
      answer != null &&
      work.isNotEmpty;

  /// Outer `WorkHeader` is shown for ended turns with recorded work (or
  /// interrupted runs with a runId).
  bool get showWorkHeader =>
      isEnded &&
      (work.isNotEmpty ||
          (runId != null && status == TimelineTurnStatus.interrupted));
}

/// Layer-2 entry inside a turn's `WorkList`: either a single standalone item or
/// a merged `SummaryGroup` of 2+ consecutive joinable items.
sealed class WorkListEntry {
  const WorkListEntry({required this.key});

  final String key;
}

final class WorkSingleEntry extends WorkListEntry {
  WorkSingleEntry(this.item) : super(key: item.key);

  final TurnWorkItem item;
}

final class WorkSummaryGroupEntry extends WorkListEntry {
  WorkSummaryGroupEntry({required super.key, required this.items});

  final List<TurnWorkItem> items;
}

/// Summary statistics and priority icon for a [WorkSummaryGroupEntry].
final class WorkGroupSummary {
  const WorkGroupSummary({
    required this.label,
    required this.singleFileLabel,
    required this.iconKind,
    required this.files,
    required this.filesOnly,
    required this.explored,
    required this.commands,
    required this.editsWithoutPath,
  });

  final String label;
  final String? singleFileLabel;
  final TimelineToolKind? iconKind;
  final List<String> files;
  final bool filesOnly;
  final int explored;
  final int commands;
  final int editsWithoutPath;
}

/// Formats turn duration in concise Chinese (`用时 5 秒`, `1 分 5 秒`),
/// rounding up/nearest with a 1-second floor and at most 2 units.
String formatTimelineDuration(Duration duration) {
  final totalSeconds = (duration.inMilliseconds / 1000).round().clamp(
    1,
    9999999,
  );
  var remaining = totalSeconds;
  final parts = <String>[];
  for (final (int size, String unit) in const <(int, String)>[
    (86400, '天'),
    (3600, '时'),
    (60, '分'),
    (1, '秒'),
  ]) {
    final value = remaining ~/ size;
    remaining %= size;
    if (value > 0) {
      parts.add('$value $unit');
    }
    if (parts.length == 2) {
      break;
    }
  }
  return parts.join(' ');
}

/// Outer `WorkHeader` label matching `work_header.dart`:
/// interrupted -> `已停止`; valid start/end -> `用时 N 秒`; fallback -> `已处理`.
String timelineWorkHeaderLabel(TimelineTurn turn) {
  if (turn.status == TimelineTurnStatus.interrupted) {
    return '已停止';
  }
  final start = turn.startedAt != null
      ? DateTime.tryParse(turn.startedAt!)
      : null;
  final end = turn.endedAt != null ? DateTime.tryParse(turn.endedAt!) : null;
  if (start == null || end == null) {
    return '已处理';
  }
  final diff = end.difference(start);
  return '用时 ${formatTimelineDuration(diff.isNegative ? Duration.zero : diff)}';
}

/// Summary category for a [TurnWorkItem]; `null` means the item is a boundary.
TimelineSummaryCategory? timelineSummaryCategory(TurnWorkItem item) {
  if (item is! TurnWorkTool) {
    return null;
  }
  if (item.pendingApproval) {
    return null;
  }
  if (_isReadOnlySessionTool(item.toolName)) {
    return TimelineSummaryCategory.explore;
  }
  if (_isSessionWriteTool(item.toolName)) {
    return TimelineSummaryCategory.run;
  }
  return switch (item.kind) {
    TimelineToolKind.read ||
    TimelineToolKind.search ||
    TimelineToolKind.fetch => TimelineSummaryCategory.explore,
    TimelineToolKind.command ||
    TimelineToolKind.browser ||
    TimelineToolKind.mcp ||
    TimelineToolKind.skill ||
    TimelineToolKind.task => TimelineSummaryCategory.run,
    TimelineToolKind.edit => TimelineSummaryCategory.change,
    TimelineToolKind.plan ||
    TimelineToolKind.ask ||
    TimelineToolKind.other => null,
  };
}

/// Whether [item] joins a consecutive `SummaryGroup`.
bool timelineJoinsSummary(TurnWorkItem item) {
  if (item is TurnWorkReasoning) {
    return true;
  }
  if (item is TurnWorkTool && item.pendingApproval) {
    return false;
  }
  return timelineSummaryCategory(item) != null;
}

/// Extracts the command string of a shell/command tool if available.
String? extractToolCommand(TurnWorkTool tool) {
  final record = _toolInputMap(tool.input);
  final raw = record['command'] ?? record['cmd'];
  if (raw is String && raw.trim().isNotEmpty) {
    return raw.trim();
  }
  if (raw is List) {
    final joined = raw.whereType<String>().join(' ').trim();
    if (joined.isNotEmpty) {
      return joined;
    }
  }
  if (tool.input is String) {
    final text = (tool.input as String).trim();
    if (text.isNotEmpty && !text.startsWith('{')) {
      return text;
    }
  }
  return null;
}

/// Extracts a concise single-line detail for a [TurnWorkTool] (filename,
/// command/description, search query, MCP server/tool, etc.).
String? extractToolDetail(TurnWorkTool tool) {
  final summary = tool.summary?.trim();
  final record = _toolInputMap(tool.input);

  if (tool.kind == TimelineToolKind.read) {
    final path =
        _pathInMap(record) ??
        (tool.input is String && !(tool.input as String).trim().startsWith('{')
            ? (tool.input as String).trim()
            : null);
    if (path != null && path.isNotEmpty) {
      return _basename(path);
    }
    return (summary != null && summary.isNotEmpty) ? summary : null;
  }

  if (tool.kind == TimelineToolKind.edit) {
    final paths = _editPaths(tool.input).toList(growable: false);
    if (paths.isNotEmpty) {
      return _basename(paths.first);
    }
    return (summary != null && summary.isNotEmpty) ? summary : null;
  }

  if (tool.kind == TimelineToolKind.command) {
    final desc = _fieldInMap(record, const <String>['description']);
    if (desc != null) {
      return desc;
    }
    final cmd = extractToolCommand(tool);
    if (cmd != null) {
      return cmd.split('\n').first.trim();
    }
    return (summary != null && summary.isNotEmpty) ? summary : null;
  }

  if (tool.kind == TimelineToolKind.search) {
    final detail = _fieldInMap(record, const <String>[
      'pattern',
      'query',
      'path',
      'filePath',
      'file_path',
      'operation',
      'sessionId',
      'threadId',
    ]);
    return detail ?? ((summary != null && summary.isNotEmpty) ? summary : null);
  }

  if (tool.kind == TimelineToolKind.fetch ||
      tool.kind == TimelineToolKind.browser) {
    return _fieldInMap(record, const <String>['description', 'url']) ??
        ((summary != null && summary.isNotEmpty) ? summary : null);
  }

  if (tool.kind == TimelineToolKind.mcp) {
    final identity = timelineMcpIdentity(tool.toolName);
    if (identity != null) {
      return '${identity.server} · ${identity.tool}';
    }
  }

  if (tool.kind == TimelineToolKind.skill) {
    return _fieldInMap(record, const <String>[
          'name',
          'skill',
          'description',
        ]) ??
        ((summary != null && summary.isNotEmpty) ? summary : null);
  }

  if (tool.kind == TimelineToolKind.task) {
    return _fieldInMap(record, const <String>[
          'description',
          'task_id',
          'taskId',
          'id',
        ]) ??
        ((summary != null && summary.isNotEmpty) ? summary : null);
  }

  return (summary != null && summary.isNotEmpty) ? summary : null;
}

/// Filters running shell tools that have neither command text nor description
/// yet so they don't occupy a blank "正在执行" row while streaming arguments.
bool isEmptyStreamingCommand(TurnWorkItem item, {required bool turnEnded}) {
  if (turnEnded || item is! TurnWorkTool) {
    return false;
  }
  if (!item.isRunning || item.pendingApproval) {
    return false;
  }
  if (item.kind != TimelineToolKind.command) {
    return false;
  }
  final cmd = extractToolCommand(item);
  if (cmd != null && cmd.trim().isNotEmpty) {
    return false;
  }
  final desc = _fieldInMap(_toolInputMap(item.input), const <String>[
    'description',
  ]);
  if (desc != null && desc.trim().isNotEmpty) {
    return false;
  }
  if (item.summary != null && item.summary!.trim().isNotEmpty) {
    return false;
  }
  return true;
}

/// Groups a turn's `work` items into Layer-2 [WorkListEntry] rows:
/// consecutive >= 2 joinable items (reasoning + explore/run/change tools) merge
/// into ONE [WorkSummaryGroupEntry]; singletons and boundary items stay single.
List<WorkListEntry> groupTurnWork(
  List<TurnWorkItem> items, {
  required bool turnEnded,
}) {
  final entries = <WorkListEntry>[];
  var run = <TurnWorkItem>[];

  void flush() {
    if (run.length >= 2) {
      entries.add(
        WorkSummaryGroupEntry(
          key: 'group-${run.first.key}',
          items: List<TurnWorkItem>.unmodifiable(run),
        ),
      );
    } else if (run.length == 1) {
      entries.add(WorkSingleEntry(run.first));
    }
    run = <TurnWorkItem>[];
  }

  for (final item in items) {
    if (isEmptyStreamingCommand(item, turnEnded: turnEnded)) {
      continue;
    }
    if (timelineJoinsSummary(item)) {
      run.add(item);
    } else {
      flush();
      entries.add(WorkSingleEntry(item));
    }
  }
  flush();
  return entries;
}

/// Last currently active item inside a summary group (running tool or
/// streaming reasoning), used for live preview while the turn is still running.
TurnWorkItem? activeSummaryWorkItem(List<TurnWorkItem> items) {
  for (final item in items.reversed) {
    if (item is TurnWorkReasoning && item.streaming) {
      return item;
    }
    if (item is TurnWorkTool && item.isRunning) {
      return item;
    }
  }
  return null;
}

/// Computes concise Chinese statistics and priority icon for a `SummaryGroup`.
///
/// Matches `timeline_work.dart` + `summary-groups.ts`:
/// - Reasoning joins groups without counting in tool numbers; reasoning-only
///   groups report `思考过程`.
/// - Priority icon: `browser > change > run > explore`.
WorkGroupSummary summarizeWorkGroup(
  List<TurnWorkItem> items, {
  required bool finished,
}) {
  var explored = 0;
  var commands = 0;
  var editsWithoutPath = 0;
  TimelineToolKind? iconKind;
  var iconRank = 99;
  final seenPaths = <String>{};
  final changedFiles = <String>[];

  for (final item in items) {
    if (item is! TurnWorkTool) {
      continue;
    }
    final category = timelineSummaryCategory(item);
    if (category == null) {
      continue;
    }
    final rank = item.kind == TimelineToolKind.browser
        ? 0
        : category == TimelineSummaryCategory.change
        ? 1
        : category == TimelineSummaryCategory.run
        ? 2
        : 3;
    if (rank < iconRank) {
      iconRank = rank;
      iconKind =
          category == TimelineSummaryCategory.explore &&
              item.kind == TimelineToolKind.mcp
          ? TimelineToolKind.search
          : item.kind;
    }

    switch (category) {
      case TimelineSummaryCategory.explore:
        explored += 1;
      case TimelineSummaryCategory.run:
        commands += 1;
      case TimelineSummaryCategory.change:
        final paths = _editPaths(item.input).toList(growable: false);
        if (paths.isEmpty) {
          final fallback = item.summary?.trim();
          if (fallback != null &&
              fallback.isNotEmpty &&
              !fallback.contains(' ')) {
            final canonical = _canonicalPath(fallback);
            if (seenPaths.add(canonical)) {
              changedFiles.add(fallback);
            }
          } else {
            editsWithoutPath += 1;
          }
        } else {
          for (final path in paths) {
            final canonical = _canonicalPath(path);
            if (seenPaths.add(canonical)) {
              changedFiles.add(path);
            }
          }
        }
    }
  }

  final tense = finished ? '已' : '';
  final labels = <String>[
    if (explored > 0) '$tense查阅 $explored 项',
    if (commands > 0) '$tense执行 $commands 命令',
    if (changedFiles.isNotEmpty) '$tense修改 ${changedFiles.length} 文件',
    if (editsWithoutPath > 0) '$tense修改 $editsWithoutPath 次',
  ];
  final filesOnly =
      explored == 0 &&
      commands == 0 &&
      changedFiles.isNotEmpty &&
      editsWithoutPath == 0;

  return WorkGroupSummary(
    label: labels.isEmpty ? '思考过程' : labels.join('，'),
    singleFileLabel: filesOnly && changedFiles.length == 1 ? '$tense修改' : null,
    iconKind: iconKind,
    files: List<String>.unmodifiable(changedFiles),
    filesOnly: filesOnly,
    explored: explored,
    commands: commands,
    editsWithoutPath: editsWithoutPath,
  );
}

final class _MutableTurn {
  _MutableTurn({
    required this.key,
    required this.firstSeq,
    required this.status,
    this.runId,
    this.startedAt,
  });

  String key;
  RunId? runId;
  int firstSeq;
  int? userSeq;
  String? userText;
  final List<ImageAttachmentRef> userAttachments = <ImageAttachmentRef>[];
  String? userAt;
  TimelineTurnStatus status;
  String? startedAt;
  String? endedAt;
  final List<TurnWorkItem> work = <TurnWorkItem>[];
  final Map<String, int> toolIndexById = <String, int>{};
  final Map<String, int> subagentIndexById = <String, int>{};
  final Map<String, int> questionIndexById = <String, int>{};
  final List<TurnNoticeItem> notices = <TurnNoticeItem>[];
  final List<TurnCheckpointItem> manualCheckpoints = <TurnCheckpointItem>[];
  final List<({RequestId id, ApprovalPayload approval})> pendingApprovals =
      <({RequestId id, ApprovalPayload approval})>[];
  bool hasQuestionEvents = false;
  bool hasUnansweredQuestion = false;
  String? error;
  String? interruptedReason;

  bool get isEnded =>
      status == TimelineTurnStatus.completed ||
      status == TimelineTurnStatus.failed ||
      status == TimelineTurnStatus.interrupted;

  bool get hasUserPrompt =>
      (userText != null && userText!.trim().isNotEmpty) ||
      userAttachments.isNotEmpty;

  bool get isUnboundUserOnly =>
      runId == null &&
      hasUserPrompt &&
      work.isEmpty &&
      notices.isEmpty &&
      error == null &&
      interruptedReason == null;
}

/// Builds Layer-1 [TimelineTurn] units from persisted [ThreadEvent]s, active
/// pending requests, and optional live [StreamingRunBuffer] / [RunSummary].
///
/// Faithfully pairs `MessageUser` (even when `runId == null`) into the same
/// Turn as the immediately following `RunQueued` / `RunStarted` / run events,
/// filters `baseline`/`final` checkpoints out of `work`, keeps intermediate
/// assistant messages inside `work`, and pops ONLY the final assistant message
/// as `turn.answer` once the turn ends.
List<TimelineTurn> buildTimelineTurns(
  List<ThreadEvent> events, {
  List<PendingRequestView> pendingRequests = const <PendingRequestView>[],
  StreamingRunBuffer? streaming,
  RunSummary? activeRun,
}) {
  final sorted = List<ThreadEvent>.of(events)
    ..sort((a, b) => a.seq.compareTo(b.seq));

  // Pre-collect resolved approval/question request IDs across the event stream.
  final resolvedApprovals = <RequestId>{};
  final answeredQuestions = <RequestId>{};
  for (final event in sorted) {
    switch (event.payload) {
      case ThreadEventPayloadApprovalResolved(:final requestId):
        resolvedApprovals.add(requestId);
      case ThreadEventPayloadQuestionAnswered(:final requestId):
        answeredQuestions.add(requestId);
      default:
        break;
    }
  }

  final turns = <_MutableTurn>[];
  final turnsByRunId = <RunId, _MutableTurn>{};

  _MutableTurn turnForEvent(ThreadEvent event) {
    final runId = event.runId;
    if (runId != null) {
      final existing = turnsByRunId[runId];
      if (existing != null) {
        return existing;
      }
      // CRITICAL: Pair a preceding runId-less MessageUser directly into the
      // same Turn as the immediately following RunQueued / RunStarted / run!
      if (turns.isNotEmpty && turns.last.isUnboundUserOnly) {
        final adopted = turns.last;
        adopted.runId = runId;
        adopted.key = runId;
        adopted.status = TimelineTurnStatus.running;
        adopted.startedAt ??= event.createdAt;
        turnsByRunId[runId] = adopted;
        return adopted;
      }
      final created = _MutableTurn(
        key: runId,
        runId: runId,
        firstSeq: event.seq,
        status: TimelineTurnStatus.running,
        startedAt: event.createdAt,
      );
      turns.add(created);
      turnsByRunId[runId] = created;
      return created;
    }

    // runId == null events:
    // - MessageUser always opens a new unbound turn (may be adopted by next run).
    if (event.payload is ThreadEventPayloadMessageUser) {
      final created = _MutableTurn(
        key: 'seq-${event.seq}',
        firstSeq: event.seq,
        status: TimelineTurnStatus.completed,
        startedAt: event.createdAt,
      );
      turns.add(created);
      return created;
    }

    // - Baseline/final checkpoints with runId == null attach to the latest turn
    //   without breaking unbound user adoption (and are ignored anyway).
    if (turns.isNotEmpty) {
      final last = turns.last;
      if (last.isUnboundUserOnly &&
          event.payload is ThreadEventPayloadMessageAssistant) {
        return last;
      }
      if (!last.isEnded && last.runId != null) {
        return last;
      }
    }

    final standalone = _MutableTurn(
      key: 'seq-${event.seq}',
      firstSeq: event.seq,
      status: TimelineTurnStatus.completed,
      startedAt: event.createdAt,
    );
    turns.add(standalone);
    return standalone;
  }

  for (final event in sorted) {
    final payload = event.payload;

    // Baseline and final checkpoints stay completely out of turn.work so they
    // never split summary groups or clutter the timeline.
    if (payload is ThreadEventPayloadCheckpointCreated &&
        (payload.phase == CheckpointPhase.baseline ||
            payload.phase == CheckpointPhase.finalValue)) {
      if (event.runId != null && !turnsByRunId.containsKey(event.runId)) {
        // Still allow an unbound MessageUser to bind if baseline checkpoint is
        // the very first event carrying the new runId.
        if (turns.isNotEmpty && turns.last.isUnboundUserOnly) {
          final adopted = turns.last;
          adopted.runId = event.runId;
          adopted.key = event.runId!;
          adopted.status = TimelineTurnStatus.running;
          adopted.startedAt ??= event.createdAt;
          turnsByRunId[event.runId!] = adopted;
        }
      }
      continue;
    }

    // Skip subagent parent-scoped internal events from the top-level timeline.
    if (_hasParentToolUseId(payload)) {
      continue;
    }

    final turn = turnForEvent(event);

    switch (payload) {
      case ThreadEventPayloadMessageUser(:final text, :final attachments):
        if (text.trim().isEmpty && attachments.isEmpty) {
          break;
        }
        // If a second user message arrives on an already-populated turn, split.
        if (turn.hasUserPrompt && turn.work.isNotEmpty) {
          final fresh =
              _MutableTurn(
                  key: 'seq-${event.seq}',
                  firstSeq: event.seq,
                  status: TimelineTurnStatus.completed,
                  startedAt: event.createdAt,
                )
                ..userSeq = event.seq
                ..userText = text.trim().isEmpty ? null : text
                ..userAt = event.createdAt;
          fresh.userAttachments.addAll(attachments);
          turns.add(fresh);
        } else {
          turn.userSeq = event.seq;
          if (text.trim().isNotEmpty) {
            turn.userText = text;
          }
          if (attachments.isNotEmpty) {
            turn.userAttachments.addAll(attachments);
          }
          turn.userAt = event.createdAt;
        }

      case ThreadEventPayloadRunQueued():
        if (!turn.isEnded) {
          turn.status = TimelineTurnStatus.queued;
        }
        turn.startedAt ??= event.createdAt;

      case ThreadEventPayloadRunStarted():
        if (!turn.isEnded) {
          turn.status = TimelineTurnStatus.running;
        }
        turn.startedAt = event.createdAt;

      case ThreadEventPayloadMessageAssistant(:final text):
        if (text.isEmpty) {
          break;
        }
        turn.work.add(
          TurnWorkMessage(
            seq: event.seq,
            key: 'msg-${event.seq}',
            text: text,
            createdAt: event.createdAt,
          ),
        );

      case ThreadEventPayloadReasoning(:final text):
        if (text.trim().isEmpty) {
          break;
        }
        turn.work.add(
          TurnWorkReasoning(
            seq: event.seq,
            key: 'reasoning-${event.seq}',
            text: text,
          ),
        );

      case ThreadEventPayloadToolStarted(
        :final toolId,
        :final toolName,
        :final summary,
        :final input,
      ):
        if (_isHiddenToolName(toolName)) {
          break;
        }
        final existingIdx = turn.toolIndexById[toolId];
        if (existingIdx != null && turn.work[existingIdx] is TurnWorkTool) {
          final prev = turn.work[existingIdx] as TurnWorkTool;
          turn.work[existingIdx] = prev.copyWith(
            summary: summary ?? prev.summary,
            input: input ?? prev.input,
          );
          break;
        }
        final kind = timelineToolKindForName(toolName);
        turn.toolIndexById[toolId] = turn.work.length;
        turn.work.add(
          TurnWorkTool(
            seq: event.seq,
            key: 'tool-$toolId',
            toolId: toolId,
            toolName: toolName,
            kind: kind,
            summary: summary,
            input: input,
            status: TurnToolStatus.running,
          ),
        );

      case ThreadEventPayloadToolCompleted(
        :final toolId,
        :final toolName,
        :final output,
        :final isError,
      ):
        if (_isHiddenToolName(toolName)) {
          break;
        }
        final nextStatus = isError
            ? TurnToolStatus.failed
            : TurnToolStatus.completed;
        final existingIdx = turn.toolIndexById[toolId];
        if (existingIdx != null && turn.work[existingIdx] is TurnWorkTool) {
          final prev = turn.work[existingIdx] as TurnWorkTool;
          turn.work[existingIdx] = prev.copyWith(
            output: output ?? prev.output,
            status: nextStatus,
          );
        } else {
          final kind = timelineToolKindForName(toolName);
          turn.toolIndexById[toolId] = turn.work.length;
          turn.work.add(
            TurnWorkTool(
              seq: event.seq,
              key: 'tool-$toolId',
              toolId: toolId,
              toolName: toolName,
              kind: kind,
              output: output,
              status: nextStatus,
            ),
          );
        }

      case ThreadEventPayloadSubagentStarted(
        :final toolId,
        :final name,
        :final prompt,
      ):
        turn.subagentIndexById[toolId] = turn.work.length;
        turn.work.add(
          TurnWorkSubagent(
            seq: event.seq,
            key: 'subagent-$toolId',
            toolId: toolId,
            name: name,
            prompt: prompt,
          ),
        );

      case ThreadEventPayloadSubagentCompleted(
        :final toolId,
        :final isError,
        :final summary,
      ):
        final existingIdx = turn.subagentIndexById[toolId];
        if (existingIdx != null && turn.work[existingIdx] is TurnWorkSubagent) {
          final prev = turn.work[existingIdx] as TurnWorkSubagent;
          turn.work[existingIdx] = TurnWorkSubagent(
            seq: prev.seq,
            key: prev.key,
            toolId: prev.toolId,
            name: prev.name,
            prompt: prev.prompt,
            summary: summary,
            completed: true,
            isError: isError,
          );
        } else {
          turn.subagentIndexById[toolId] = turn.work.length;
          turn.work.add(
            TurnWorkSubagent(
              seq: event.seq,
              key: 'subagent-$toolId',
              toolId: toolId,
              summary: summary,
              completed: true,
              isError: isError,
            ),
          );
        }

      case ThreadEventPayloadPlanUpdated(:final steps):
        if (steps.isNotEmpty) {
          turn.work.add(
            TurnWorkPlan(
              seq: event.seq,
              key: 'plan-${event.seq}',
              steps: steps,
            ),
          );
        }

      case ThreadEventPayloadApprovalRequested(
        :final requestId,
        :final approval,
      ):
        if (!resolvedApprovals.contains(requestId)) {
          turn.pendingApprovals.add((id: requestId, approval: approval));
          if (turn.status == TimelineTurnStatus.running) {
            turn.status = TimelineTurnStatus.waiting;
          }
        }

      case ThreadEventPayloadApprovalResolved():
        break;

      case ThreadEventPayloadQuestionRequested(
        :final requestId,
        :final questions,
      ):
        turn.hasQuestionEvents = true;
        final isAnswered = answeredQuestions.contains(requestId);
        if (!isAnswered) {
          turn.hasUnansweredQuestion = true;
          if (turn.status == TimelineTurnStatus.running) {
            turn.status = TimelineTurnStatus.waiting;
          }
        }
        // Only show answered question markers inside work (live unanswered
        // questions are anchored above the composer in `thread-pending-dock`).
        if (isAnswered) {
          turn.questionIndexById[requestId] = turn.work.length;
          turn.work.add(
            TurnWorkQuestion(
              seq: event.seq,
              key: 'question-$requestId',
              requestId: requestId,
              questionCount: questions.length,
              answered: true,
            ),
          );
        }

      case ThreadEventPayloadQuestionAnswered():
        break;

      case ThreadEventPayloadCheckpointCreated(
        :final checkpointId,
        :final label,
        :final phase,
      ):
        // Only manual checkpoints reach here (baseline/final filtered above).
        turn.manualCheckpoints.add(
          TurnCheckpointItem(
            seq: event.seq,
            checkpointId: checkpointId,
            phase: phase,
            label: label,
          ),
        );

      case ThreadEventPayloadNotice(:final level, :final message):
        turn.notices.add(
          TurnNoticeItem(
            seq: event.seq,
            level: level ?? NoticeLevel.info,
            message: message,
          ),
        );

      case ThreadEventPayloadRunCompleted():
        turn.status = TimelineTurnStatus.completed;
        turn.endedAt = event.createdAt;

      case ThreadEventPayloadRunFailed(:final message):
        turn.status = TimelineTurnStatus.failed;
        turn.endedAt = event.createdAt;
        turn.error = message;

      case ThreadEventPayloadRunInterrupted(:final reason):
        turn.status = TimelineTurnStatus.interrupted;
        turn.endedAt = event.createdAt;
        turn.interruptedReason = reason;

      case ThreadEventPayloadUnknown(:final rawKind):
        turn.notices.add(
          TurnNoticeItem(
            seq: event.seq,
            level: NoticeLevel.info,
            message: '未识别事件（$rawKind）',
          ),
        );
    }
  }

  // Merge live activeRun / streaming buffer into the matching open turn, or
  // append a live turn if runStart succeeded before persisted events arrived.
  _MutableTurn? activeTurn;
  if (activeRun != null) {
    activeTurn = turnsByRunId[activeRun.id];
    if (activeTurn == null) {
      if (turns.isNotEmpty && turns.last.isUnboundUserOnly) {
        activeTurn = turns.last
          ..runId = activeRun.id
          ..key = activeRun.id
          ..startedAt ??= activeRun.startedAt;
        turnsByRunId[activeRun.id] = activeTurn;
      } else {
        final nextSeq = sorted.isEmpty ? 1 : sorted.last.seq + 1;
        activeTurn = _MutableTurn(
          key: activeRun.id,
          runId: activeRun.id,
          firstSeq: nextSeq,
          status: _turnStatusFromRun(activeRun.status),
          startedAt: activeRun.startedAt,
        );
        turns.add(activeTurn);
        turnsByRunId[activeRun.id] = activeTurn;
      }
    }
    if (!activeTurn.isEnded) {
      activeTurn.status = _turnStatusFromRun(activeRun.status);
    }
  } else if (streaming != null && streaming.hasVisibleContent) {
    activeTurn = turnsByRunId[streaming.runId];
    activeTurn ??= turns.reversed.cast<_MutableTurn?>().firstWhere(
      (t) => t != null && !t.isEnded,
      orElse: () => null,
    );
    if (activeTurn == null) {
      final nextSeq = sorted.isEmpty ? 1 : sorted.last.seq + 1;
      activeTurn = _MutableTurn(
        key: streaming.runId,
        runId: streaming.runId,
        firstSeq: nextSeq,
        status: TimelineTurnStatus.running,
      );
      turns.add(activeTurn);
      turnsByRunId[streaming.runId] = activeTurn;
    }
  }

  // Attach live streaming tool outputs and live reasoning to the active turn.
  String? activeStreamingText;
  if (activeTurn != null &&
      !activeTurn.isEnded &&
      streaming != null &&
      (activeTurn.runId == null || activeTurn.runId == streaming.runId)) {
    for (final entry in streaming.toolOutputs.entries) {
      if (entry.value.isEmpty) {
        continue;
      }
      final idx = activeTurn.toolIndexById[entry.key];
      if (idx != null && activeTurn.work[idx] is TurnWorkTool) {
        final existing = activeTurn.work[idx] as TurnWorkTool;
        if (existing.isRunning) {
          activeTurn.work[idx] = existing.copyWith(liveOutput: entry.value);
        }
      } else {
        final anchorSeq = activeTurn.work.isEmpty
            ? activeTurn.firstSeq
            : activeTurn.work.last.seq;
        activeTurn.toolIndexById[entry.key] = activeTurn.work.length;
        activeTurn.work.add(
          TurnWorkTool(
            seq: anchorSeq,
            key: 'tool-${entry.key}',
            toolId: entry.key,
            toolName: entry.key,
            kind: timelineToolKindForName(entry.key),
            liveOutput: entry.value,
            status: TurnToolStatus.running,
          ),
        );
      }
    }
    if (streaming.reasoning.trim().isNotEmpty) {
      final anchorSeq = activeTurn.work.isEmpty
          ? activeTurn.firstSeq
          : activeTurn.work.last.seq;
      activeTurn.work.add(
        TurnWorkReasoning(
          seq: anchorSeq,
          key: 'live-reasoning-${activeTurn.key}',
          text: streaming.reasoning,
          streaming: true,
        ),
      );
    }
    if (streaming.text.isNotEmpty) {
      activeStreamingText = streaming.text;
    }
  }

  // Incorporate live pending requests from `approvalProvider` into the target
  // open turn so pending-approval tools are excluded from summary groups and
  // the turn status reflects `waiting`.
  if (pendingRequests.isNotEmpty) {
    final fallbackOpen = turns.reversed.cast<_MutableTurn?>().firstWhere(
      (t) => t != null && !t.isEnded,
      orElse: () => null,
    );
    for (final req in pendingRequests) {
      final target =
          (req.runId.isNotEmpty ? turnsByRunId[req.runId] : null) ??
          fallbackOpen;
      if (target == null || target.isEnded) {
        continue;
      }
      if (req.kind == PendingRequestKind.approval && req.approval != null) {
        final already = target.pendingApprovals.any((p) => p.id == req.id);
        if (!already) {
          target.pendingApprovals.add((id: req.id, approval: req.approval!));
        }
        target.status = TimelineTurnStatus.waiting;
      } else if (req.kind == PendingRequestKind.question) {
        target.hasUnansweredQuestion = true;
        target.status = TimelineTurnStatus.waiting;
      }
    }
  }

  // Finalize every turn (pop final assistant message on ended turns, stop
  // unfinished tools, mark pending-approval tools, dedupe ask-user tool).
  final result = <TimelineTurn>[];
  for (final draft in turns) {
    if (draft.runId == null && draft.status != TimelineTurnStatus.running) {
      draft.endedAt ??= draft.startedAt;
    }

    var work = List<TurnWorkItem>.of(draft.work);
    if (draft.hasQuestionEvents) {
      work = work
          .where(
            (item) =>
                item is! TurnWorkTool || item.kind != TimelineToolKind.ask,
          )
          .toList();
    }

    final ended = draft.isEnded;
    if (ended) {
      work = work.map(_stopUnfinished).toList();
    }

    // Pop ONLY the final assistant message as `turn.answer` when ended.
    String? answer;
    int? answerSeq;
    String? answerAt;
    if (ended && work.isNotEmpty && work.last is TurnWorkMessage) {
      final lastMsg = work.removeLast() as TurnWorkMessage;
      answer = lastMsg.text;
      answerSeq = lastMsg.seq;
      answerAt = lastMsg.createdAt;
    }

    // Mark running tools awaiting approval so Layer 2 excludes them from groups.
    final activePendingApprovals = ended
        ? const <({RequestId id, ApprovalPayload approval})>[]
        : draft.pendingApprovals;
    if (activePendingApprovals.isNotEmpty) {
      final pendingIds = _matchPendingApprovalToolIds(
        work,
        activePendingApprovals,
      );
      if (pendingIds.isNotEmpty) {
        work = work
            .map(
              (item) => item is TurnWorkTool && pendingIds.contains(item.toolId)
                  ? item.copyWith(pendingApproval: true)
                  : item,
            )
            .toList();
      }
    }

    final hasPending =
        !ended &&
        (activePendingApprovals.isNotEmpty || draft.hasUnansweredQuestion);

    result.add(
      TimelineTurn(
        key: draft.key,
        runId: draft.runId,
        firstSeq: draft.firstSeq,
        userSeq: draft.userSeq,
        userText: draft.userText,
        userAttachments: List<ImageAttachmentRef>.unmodifiable(
          draft.userAttachments,
        ),
        userAt: draft.userAt,
        status: draft.status,
        startedAt: draft.startedAt,
        endedAt: draft.endedAt,
        work: List<TurnWorkItem>.unmodifiable(work),
        answer: answer,
        answerSeq: answerSeq,
        answerAt: answerAt,
        notices: List<TurnNoticeItem>.unmodifiable(draft.notices),
        manualCheckpoints: List<TurnCheckpointItem>.unmodifiable(
          draft.manualCheckpoints,
        ),
        error: draft.error,
        interruptedReason: draft.interruptedReason,
        hasPendingRequest: hasPending,
        streamingText: identical(draft, activeTurn)
            ? activeStreamingText
            : null,
      ),
    );
  }

  return result;
}

TimelineTurnStatus _turnStatusFromRun(RunStatus status) {
  return switch (status) {
    RunStatus.queued => TimelineTurnStatus.queued,
    RunStatus.running => TimelineTurnStatus.running,
    RunStatus.waitingApproval ||
    RunStatus.waitingInput => TimelineTurnStatus.waiting,
    RunStatus.completed => TimelineTurnStatus.completed,
    RunStatus.failed => TimelineTurnStatus.failed,
    RunStatus.interrupted => TimelineTurnStatus.interrupted,
    RunStatus.unknown => TimelineTurnStatus.running,
  };
}

bool _hasParentToolUseId(ThreadEventPayload payload) {
  return switch (payload) {
    ThreadEventPayloadMessageAssistant(:final parentToolUseId) =>
      parentToolUseId != null && parentToolUseId.isNotEmpty,
    ThreadEventPayloadReasoning(:final parentToolUseId) =>
      parentToolUseId != null && parentToolUseId.isNotEmpty,
    ThreadEventPayloadToolStarted(:final parentToolUseId) =>
      parentToolUseId != null && parentToolUseId.isNotEmpty,
    ThreadEventPayloadToolCompleted(:final parentToolUseId) =>
      parentToolUseId != null && parentToolUseId.isNotEmpty,
    _ => false,
  };
}

TurnWorkItem _stopUnfinished(TurnWorkItem item) {
  if (item is TurnWorkTool && item.isRunning) {
    return item.copyWith(status: TurnToolStatus.stopped);
  }
  if (item is TurnWorkSubagent && !item.completed) {
    return TurnWorkSubagent(
      seq: item.seq,
      key: item.key,
      toolId: item.toolId,
      name: item.name,
      prompt: item.prompt,
      summary: item.summary,
      completed: false,
      isError: false,
      interrupted: true,
    );
  }
  return item;
}

Set<String> _matchPendingApprovalToolIds(
  List<TurnWorkItem> work,
  List<({RequestId id, ApprovalPayload approval})> approvals,
) {
  final matched = <String>{};
  final running = <TurnWorkTool>[
    for (final item in work)
      if (item is TurnWorkTool && item.isRunning) item,
  ];
  if (running.isEmpty) {
    return matched;
  }
  for (final entry in approvals) {
    final targetName = entry.approval.toolName.trim().toLowerCase();
    if (targetName.isNotEmpty) {
      TurnWorkTool? chosen;
      for (var i = running.length - 1; i >= 0; i--) {
        final candidate = running[i];
        if (candidate.toolName.trim().toLowerCase() == targetName &&
            !matched.contains(candidate.toolId)) {
          chosen = candidate;
          break;
        }
      }
      chosen ??= running.reversed.cast<TurnWorkTool?>().firstWhere(
        (c) => c != null && c.toolName.trim().toLowerCase() == targetName,
        orElse: () => null,
      );
      if (chosen != null) {
        matched.add(chosen.toolId);
        continue;
      }
    }
    if (running.length == 1) {
      matched.add(running.first.toolId);
    }
  }
  return matched;
}

Map<Object?, Object?> _toolInputMap(Object? input) {
  if (input is Map<Object?, Object?>) {
    return input;
  }
  if (input is String) {
    final trimmed = input.trim();
    if (trimmed.startsWith('{')) {
      try {
        final decoded = jsonDecode(trimmed);
        if (decoded is Map<Object?, Object?>) {
          return decoded;
        }
      } on FormatException {
        return const <Object?, Object?>{};
      }
    }
  }
  return const <Object?, Object?>{};
}

String? _fieldInMap(Map<Object?, Object?> map, List<String> keys) {
  for (final key in keys) {
    final value = map[key];
    if (value is String && value.trim().isNotEmpty) {
      return value.trim();
    }
  }
  return null;
}

String? _pathInMap(Map<Object?, Object?> map) => _fieldInMap(
  map,
  const <String>['file_path', 'path', 'filePath', 'notebook_path', 'filename'],
);

final RegExp _patchFilePattern = RegExp(
  r'^\*\*\* (?:Add|Update|Delete) File: (.+)$',
  multiLine: true,
);

Iterable<String> _editPaths(Object? rawInput) sync* {
  final Object? input;
  if (rawInput is String &&
      (rawInput.trim().startsWith('{') || rawInput.trim().startsWith('['))) {
    Object? decoded;
    try {
      decoded = jsonDecode(rawInput.trim());
    } on FormatException {
      decoded = rawInput;
    }
    input = decoded;
  } else {
    input = rawInput;
  }

  if (input is Map<Object?, Object?>) {
    final direct = _pathInMap(input);
    if (direct != null) {
      yield direct;
    }
    final changes = input['changes'] ?? input['edits'] ?? input['patch'];
    if (changes is List) {
      for (final entry in changes.whereType<Map<Object?, Object?>>()) {
        final path = _pathInMap(entry);
        if (path != null) {
          yield path;
        }
      }
    } else if (changes is String) {
      for (final match in _patchFilePattern.allMatches(changes)) {
        yield match.group(1)!.trim();
      }
    }
  } else if (input is List) {
    for (final entry in input.whereType<Map<Object?, Object?>>()) {
      final path = _pathInMap(entry);
      if (path != null) {
        yield path;
      }
    }
  } else if (input is String) {
    for (final match in _patchFilePattern.allMatches(input)) {
      yield match.group(1)!.trim();
    }
  }
}

String _canonicalPath(String value) {
  final normalized = value.replaceAll('\\', '/');
  final root =
      RegExp(r'^(?:[a-z]:/|/)', caseSensitive: false).stringMatch(normalized) ??
      '';
  final parts = <String>[];
  for (final segment in normalized.substring(root.length).split('/')) {
    if (segment.isEmpty || segment == '.') {
      continue;
    }
    if (segment == '..' && parts.isNotEmpty && parts.last != '..') {
      parts.removeLast();
    } else if (segment != '..' || root.isEmpty) {
      parts.add(segment);
    }
  }
  return '$root${parts.join('/')}';
}

String _basename(String path) => _canonicalPath(path).split('/').last;
