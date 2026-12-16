part of 'kb.dart';

bool kbTaskMatches(String query, String path, String label) {
  final terms = RegExp(r'path:"([^"]*)"|(\S+)').allMatches(query);
  final source = path.toLowerCase();
  final content = label.toLowerCase();
  for (final term in terms) {
    final raw = term.group(0)!;
    if (raw.startsWith('path:')) {
      if (!source.startsWith(
        (term.group(1) ?? raw.substring(5)).toLowerCase(),
      )) {
        return false;
      }
    } else if (!source.contains(raw.toLowerCase()) &&
        !content.contains(raw.toLowerCase())) {
      return false;
    }
  }
  return true;
}

String kbCaptureFolder(KbSummary kb) => kb.inboxDir ?? 'inbox';

String kbCaptureStem(String title, String body, DateTime now) {
  final first =
      body
          .split('\n')
          .map((s) => s.trim())
          .where((s) => s.isNotEmpty)
          .firstOrNull ??
      '';
  final value = title.trim().isEmpty
      ? first
            .replaceFirst(RegExp(r'^[#>*+ \-]+'), '')
            .replaceFirst(RegExp(r'^\[[ xX]\]\s+'), '')
      : title.trim();
  final stem = String.fromCharCodes(
    value
        .replaceFirst(RegExp(r'\.md$', caseSensitive: false), '')
        .replaceAll(RegExp(r'[\x00-\x1f/\\:*?"<>|#\[\]]'), '')
        .runes
        .take(48),
  ).trim().replaceAll(RegExp(r'^\.+|\.+$'), '').trim();
  return stem.isEmpty
      ? '速记 ${now.toIso8601String().substring(0, 16).replaceAll('T', ' ').replaceAll(':', '-')}'
      : stem;
}

String kbCaptureBody(String text, {required bool tasks, String? dueDate}) {
  if (!tasks) return text;
  final check = RegExp(r'^(?:[-+*]|\d+[.)])\s+\[[ xX]\](?:\s|$)');
  return text
      .split('\n')
      .map((line) => line.trim())
      .where((s) => s.isNotEmpty)
      .map((s) => check.hasMatch(s) ? s : '- [ ] $s')
      .map(
        (s) => dueDate == null || kbReadTaskDate(s).dueDate != null
            ? s
            : kbWithTaskDate(s, dueDate),
      )
      .join('\n');
}

/// Resolve the index only in the matching document. Task positions come from
/// the host's Markdown parser and refer to blocks excluding YAML.
int? kbTaskBlock(KbOpenTab tab, KbTaskItem item) {
  if (tab.relPath != item.relPath ||
      kbSha256Utf8(tab.workingRawContent) != item.contentSha256) {
    return null;
  }
  final blocks = markdown.DocumentBuffer.fromMarkdown(
    tab.workingRawContent,
  ).blocks;
  final i = item.blockIndex;
  if (i < 0 || i >= blocks.length || !blocks[i].isTaskItem) return null;
  return i;
}

/// Match both the original file version and the body block. Keep a local
/// draft intact if the host has already indexed a newer version.
int? kbPassageBlock(KbOpenTab tab, KbSearchHit hit) {
  final position = hit.passage;
  if (position == null ||
      tab.kbId != hit.kbId ||
      tab.relPath != hit.note.relPath ||
      tab.note.summary.noteKey != hit.note.noteKey ||
      tab.isDirty ||
      tab.hasPendingRemoteUpdate ||
      kbSha256Utf8(tab.workingRawContent) != hit.note.contentSha256) {
    return null;
  }
  final blocks = markdown.DocumentBuffer.fromMarkdown(
    tab.workingRawContent,
  ).blocks;
  final i = position.blockIndex;
  if (i < 0 ||
      i >= blocks.length ||
      kbSha256Utf8(blocks[i].source) != position.blockSha256) {
    return null;
  }
  return i;
}

int? kbSearchBlock(String raw, String query) {
  final terms = query
      .toLowerCase()
      .trim()
      .split(RegExp(r'\s+'))
      .where((t) => t.isNotEmpty && !t.startsWith('#'))
      .toSet();
  if (terms.isEmpty) return null;
  final phrase = terms.join(' ');
  final blocks = markdown.DocumentBuffer.fromMarkdown(raw).blocks;
  int? index;
  var best = 0;
  for (var i = 0; i < blocks.length; i++) {
    final source = blocks[i].source.toLowerCase();
    if (source.contains(phrase)) return i;
    final count = terms.where(source.contains).length;
    if (count > best) {
      best = count;
      index = i;
    }
  }
  return index;
}

extension KbLibraryActions on KbNotifier {
  bool _stillHere(KbSummary lib) =>
      !_disposed &&
      _libraryState.activeKbId == lib.id &&
      _libraryState.activeKb?.hostId == lib.hostId;

  /// Probe with just the original submission ID. Never send a draft on launch.
  Future<String?> reconcileCapture(KbSummary lib) async {
    final client = _activeClient;
    if (client == null || !_stillHere(lib)) return null;
    final book = ref.read(kbPersonalProvider);
    final draft = book.draft(lib);
    if (draft == null || !draft.submitted || book.editing(lib)) return null;
    try {
      final receipt = await client.capture(
        KbCaptureParams(kbId: lib.id, captureId: draft.token),
      );
      if (receipt.relPath == null ||
          !_currentClient(client) ||
          !_stillHere(lib) ||
          book.editing(lib) ||
          book.draft(lib)?.token != draft.token) {
        return null;
      }
      await book.forget(lib, draft.token, confirmed: true);
      if (_currentClient(client) && _stillHere(lib)) {
        unawaited(refreshTree(kbId: lib.id));
      }
      return receipt.relPath;
    } catch (_) {
      // Offline or older hosts cannot prove that the write reached them.
      return null;
    }
  }

  Future<String> saveCapture(
    KbSummary lib, {
    required String title,
    required String text,
    required bool tasks,
    String? captureId,
    String? dueDate,
    bool firstAttempt = true,
  }) async {
    final client = _activeClient;
    if (client == null || !_stillHere(lib)) {
      throw StateError('请先连接最初的知识库，内容仍在草稿中。');
    }
    if (text.trim().isEmpty) throw StateError('请输入要保存的内容。');
    final dir = kbCaptureFolder(lib);
    if (dir.isNotEmpty &&
        dir.split('/').any((p) => p.isEmpty || p == '.' || p == '..')) {
      throw StateError('收件箱目录无效，请检查写作设置。');
    }
    final prefix = dir.isEmpty ? '' : '$dir/';
    final stem = kbCaptureStem(title, text, ref.read(clockProvider)());
    final body = kbCaptureBody(text, tasks: tasks, dueDate: dueDate);
    var proposed = stem;
    for (var i = 2; i <= 21; i++) {
      final path = '$prefix$proposed.md';
      if (_libraryState.findTab(lib.id, path) == null &&
          offlineCache.getDraft(lib.id, path) == null) {
        break;
      }
      if (i == 21) throw StateError('同名草稿较多，请换个标题。');
      proposed = '$stem $i';
    }
    try {
      final receipt = await client.capture(
        KbCaptureParams(
          kbId: lib.id,
          captureId: captureId ?? ref.read(uuidGeneratorProvider)(),
          stem: proposed,
          body: body,
        ),
      );
      final path = receipt.relPath;
      if (path == null) throw StateError('主机未确认保存，草稿仍保留。');
      if (_currentClient(client) && _stillHere(lib)) {
        unawaited(refreshTree(kbId: lib.id));
        unawaited(_cacheCapture(client, lib, path));
      }
      return path;
    } on RpcRemoteException catch (e) {
      if (e.code != ErrorCode.methodNotFound) rethrow;
      if (!firstAttempt) throw StateError('旧版主机无法确认上次保存，请先检查收件箱。');
    }
    for (var i = 1; i <= 20; i++) {
      if (!_currentClient(client) || !_stillHere(lib)) break;
      final target = i == 1 ? '$prefix$stem.md' : '$prefix$stem $i.md';
      // Work which is still local must never be shadowed by a new file.
      if (_libraryState.findTab(lib.id, target) != null ||
          offlineCache.getDraft(lib.id, target) != null) {
        continue;
      }
      try {
        final result = await client.createNote(
          KbNoteCreateParams(kbId: lib.id, relPath: target, body: body),
        );
        final path = result.note.summary.relPath;
        if (_currentClient(client) && _stillHere(lib)) {
          _recordOwnWrittenRevision(
            KbOfflineCache.noteKeyFor(lib.id, path),
            result.note.summary.revision,
          );
          // A successful create remains authoritative even if this device
          // cannot warm its local cache. A retry would duplicate the note.
          try {
            await offlineCache.cacheNote(lib.id, result.note);
          } catch (_) {
            if (_currentClient(client)) reportError('已保存到主机，但未能更新离线缓存。');
          }
          if (_currentClient(client) && _stillHere(lib)) {
            unawaited(refreshTree(kbId: lib.id));
          }
        }
        return path;
      } on RpcRemoteException catch (e) {
        if (e.code != ErrorCode.conflict) rethrow;
      }
    }
    if (!_currentClient(client) || !_stillHere(lib)) {
      throw StateError('连接已改变，请返回原知识库。');
    }
    throw StateError('同名笔记较多，请换个标题。');
  }

  Future<void> _cacheCapture(
    KbRpcClient client,
    KbSummary lib,
    String path,
  ) async {
    try {
      final result = await client.readNote(
        KbNoteReadParams(kbId: lib.id, relPath: path),
      );
      if (!_currentClient(client) || !_stillHere(lib)) return;
      await offlineCache.cacheNote(lib.id, result.note);
    } catch (_) {
      if (_currentClient(client) && _stillHere(lib)) {
        reportError('已保存到主机，但未能更新离线缓存。');
      }
    }
  }

  Future<KbTaskListResult> queryTasks(
    KbSummary lib, {
    bool? checked,
    String? due,
    String query = '',
    int offset = 0,
    int limit = 40,
  }) async {
    if (!_stillHere(lib)) throw StateError('知识库已切换，请重新打开。');
    final today = kbIsoDay(ref.read(clockProvider)());
    final client = _activeClient;
    if (client == null) {
      return _cachedTasks(lib.id, checked, query, offset, limit, today, due);
    }
    final result = await client.listTasks(
      KbTaskListParams(
        today: today,
        due: due,
        kbId: lib.id,
        checked: checked,
        query: query.trim().isEmpty ? null : query.trim(),
        offset: offset,
        limit: limit,
      ),
    );
    if (!_currentClient(client) || !_stillHere(lib) || result.kbId != lib.id) {
      throw StateError('知识库连接已改变。');
    }
    if (due != null && result.dueToday == null) {
      throw StateError('请升级主机以使用到期日筛选。');
    }
    return result;
  }

  KbTaskListResult _cachedTasks(
    KbId id,
    bool? checked,
    String query,
    int offset,
    int limit,
    String today,
    String? due,
  ) {
    final items = <KbTaskItem>[];
    for (final cached in offlineCache.recentNotesNewestFirst) {
      if (cached.kbId != id) continue;
      final note = cached.detail;
      final path = note.summary.relPath;
      final body =
          _libraryState.findTab(id, path)?.workingRawContent ??
          offlineCache.getDraft(id, path)?.rawContent ??
          note.rawContent;
      final blocks = markdown.DocumentBuffer.fromMarkdown(body).blocks;
      final sha = kbSha256Utf8(body);
      var line = 1;
      for (final (i, b) in blocks.indexed) {
        if (b.isTaskItem) {
          final label = b.source
              .substring(b.metadata.taskBracketEndUtf16)
              .trim();
          if (kbTaskMatches(query, path, label)) {
            final parsed = kbReadTaskDate(label);
            items.add(
              KbTaskItem(
                relPath: path,
                label: parsed.label,
                dueDate: parsed.dueDate,
                blockIndex: i,
                checked: b.metadata.taskChecked!,
                revision: note.summary.revision,
                contentSha256: sha,
                line: line,
              ),
            );
          }
        }
        line += '\n'.allMatches(b.source + b.separatorAfter).length;
      }
    }
    items.sort(
      (a, b) => a.relPath == b.relPath
          ? a.blockIndex.compareTo(b.blockIndex)
          : a.relPath.compareTo(b.relPath),
    );
    return kbTaskPage(
      items: items,
      kbId: id,
      checked: checked,
      today: today,
      due: due,
      limit: limit,
      offset: offset,
    );
  }

  /// Return the inverse operation with the acknowledged revision for Undo.
  Future<KbTaskSetCheckedParams> applyTask(
    KbSummary lib,
    KbTaskSetCheckedParams change, {
    ({String? value})? deadline,
  }) async {
    final client = _activeClient;
    if (client == null || !_stillHere(lib) || lib.id != change.kbId) {
      throw StateError('重新连接原主机后才能更改待办。');
    }
    final path = change.relPath;
    final tab = _libraryState.findTab(lib.id, path);
    final key = KbOfflineCache.noteKeyFor(lib.id, path);
    if (tab?.isDirty == true ||
        tab?.activeConflict != null ||
        _saveTails.containsKey(key) ||
        offlineCache.getDraft(lib.id, path) != null ||
        !_fileOperations.add(key)) {
      throw StateError('来源笔记有尚未保存的更改，请先保存。');
    }
    try {
      final result = deadline == null
          ? await client.setTaskChecked(change)
          : await client.setTaskDue(
              KbTaskSetDueParams(target: change, dueDate: deadline.value),
            );
      if (!_currentClient(client) || !_stillHere(lib)) {
        throw StateError('连接已切换，请在原知识库中核对待办。');
      }
      final undo = KbTaskSetCheckedParams(
        kbId: lib.id,
        relPath: path,
        blockIndex: change.blockIndex,
        checked: deadline == null ? !change.checked : change.checked,
        baseRevision: result.revision,
        expectedSha256: result.contentSha256,
      );
      if (tab != null && _sameEditor(tab)) {
        await openNote(path, kbId: lib.id, activate: false);
      } else if (tab == null &&
          offlineCache.readCachedNote(lib.id, path) != null) {
        try {
          final read = await client.readNote(
            KbNoteReadParams(kbId: lib.id, relPath: path),
          );
          if (_currentClient(client) && _stillHere(lib)) {
            await offlineCache.cacheNote(lib.id, read.note);
          }
        } catch (_) {
          if (_currentClient(client)) reportError('待办已更新，本地缓存暂未刷新。');
        }
      }
      return undo;
    } on RpcRemoteException catch (e) {
      if (e.code == ErrorCode.conflict) throw StateError('原文已更改，列表已刷新，请核对后重试。');
      rethrow;
    } finally {
      if (_currentClient(client)) _fileOperations.remove(key);
    }
  }
}
