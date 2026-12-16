import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/providers.dart';
import 'kb_editor_view.dart';

/// Device-local information for exactly one paired host. A disconnected or
/// evicted note must still allow the user to rescue the queued Markdown.
class KbSyncCenter extends ConsumerStatefulWidget {
  const KbSyncCenter({super.key, required this.hostId});
  final HostId hostId;
  static Future<void> open(BuildContext context, HostId host) => Navigator.of(
    context,
  ).push<void>(MaterialPageRoute(builder: (_) => KbSyncCenter(hostId: host)));

  @override
  ConsumerState<KbSyncCenter> createState() => _KbSyncCenterState();
}

String _library(KbState state, KbId id) =>
    state.kbs.where((k) => k.id == id).firstOrNull?.name ?? '原知识库暂不可用';
String _time(String raw) {
  final date = DateTime.tryParse(raw)?.toLocal();
  if (date == null) return '';
  return date.toString().substring(0, 16);
}

class _KbSyncCenterState extends ConsumerState<KbSyncCenter> {
  bool _cached = false, _working = false;
  bool get _current => mounted && ref.read(kbProvider).hostId == widget.hostId;
  void _notify(String message) {
    if (_current) {
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(SnackBar(content: Text(message)));
    }
  }

  Future<void> _sync() async {
    if (!_current || _working) return;
    setState(() => _working = true);
    try {
      if (ref.read(kbProvider).isOnline) {
        await ref.read(kbProvider.notifier).flushPendingDrafts();
      } else {
        final ok = await ref
            .read(connectionProvider.notifier)
            .connectToHost(widget.hostId, restart: true);
        if (!ok) _notify('尚未连上原主机，草稿仍在本机。');
      }
    } catch (_) {
      _notify('未能完成同步，请检查网络后重试。');
    } finally {
      if (mounted) setState(() => _working = false);
    }
  }

  Future<void> _clear() async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('清理已同步的阅读缓存？'),
        content: const Text(
          '只清理当前主机的本机笔记副本。待同步草稿、未核对的冲突副本、附件和主机原文会保留。清理后需联网重新打开这些笔记。',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: const Text('取消'),
          ),
          TextButton(
            key: const ValueKey('kb-sync-confirm-clear'),
            onPressed: () => Navigator.pop(ctx, true),
            child: const Text('清理阅读缓存'),
          ),
        ],
      ),
    );
    if (ok != true || !_current) return;
    final done = await ref.read(kbProvider.notifier).clearReadCache();
    _notify(done ? '已清理可重新读取的笔记缓存。' : '未能清理，草稿仍在本机。');
  }

  Future<void> _open(KbId kb, String path) async {
    if (!_current) return;
    final tab = await ref.read(kbProvider.notifier).openNote(path, kbId: kb);
    if (!_current) return;
    if (!mounted) return;
    if (tab == null || ref.read(kbProvider).activeTabKey != tab.key) {
      _notify('暂时无法打开，请连接原主机后再试。');
      return;
    }
    await Navigator.of(
      context,
    ).push<void>(MaterialPageRoute(builder: (_) => const KbNoteEditorPage()));
  }

  Widget _title(String text) => Padding(
    padding: const EdgeInsets.only(top: 20, bottom: 8),
    child: Text(
      text,
      style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 16),
    ),
  );
  Widget _hint(String text) => Text(
    text,
    style: TextStyle(
      color: PigcodeColors.of(context).textSecondary,
      fontSize: 13,
      height: 1.5,
    ),
  );

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(kbProvider);
    final cache = ref.read(kbProvider.notifier).offlineCache;
    final host = ref.watch(connectionProvider);
    if (state.hostId != widget.hostId || cache.hostId != widget.hostId) {
      return Scaffold(
        appBar: AppBar(title: const Text('同步与离线')),
        body: const Center(child: Text('已切换主机，请返回原主机查看。')),
      );
    }
    final drafts = state.pendingDrafts.values.toList()
      ..sort((a, b) => b.queuedAtIso.compareTo(a.queuedAtIso));
    final copies = state.conflictCopyNotices;
    final recent = cache.recentNotesNewestFirst;
    final busy = state.syncingDrafts || _working;
    final c = PigcodeColors.of(context);
    return Scaffold(
      appBar: AppBar(title: const Text('同步与离线')),
      body: SafeArea(
        child: ListView(
          padding: const EdgeInsets.fromLTRB(18, 12, 18, 32),
          children: [
            Row(
              children: [
                Icon(
                  state.isOnline
                      ? Icons.cloud_done_outlined
                      : Icons.cloud_off_outlined,
                  color: state.isOnline ? c.success : c.warning,
                  size: 21,
                ),
                const SizedBox(width: 9),
                Expanded(
                  child: Text(
                    '${host.activeHostName ?? "原主机"} · ${state.isOnline ? "已连接" : "离线"}',
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                ),
                if (!state.isOnline || drafts.isNotEmpty)
                  OutlinedButton(
                    key: const ValueKey('kb-sync-now'),
                    onPressed: busy ? null : _sync,
                    child: Text(
                      busy
                          ? '处理中…'
                          : state.isOnline
                          ? '重试同步'
                          : '重新连接',
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 10),
            _hint(
              state.isOnline
                  ? '只显示这台手机与当前主机之间的记录。'
                  : '可先打开草稿或已缓存的笔记。连接原主机后会自动尝试同步。',
            ),
            const SizedBox(height: 14),
            SegmentedButton<bool>(
              showSelectedIcon: false,
              selected: {_cached},
              onSelectionChanged: (s) => setState(() => _cached = s.first),
              segments: [
                const ButtonSegment(
                  value: false,
                  label: Text('同步清单', key: ValueKey('kb-sync-list')),
                ),
                ButtonSegment(
                  value: true,
                  label: Text(
                    '离线阅读 · ${recent.length}',
                    key: const ValueKey('kb-sync-cache'),
                  ),
                ),
              ],
            ),
            if (!_cached) ...[
              _title('待同步 · ${drafts.length}'),
              if (cache.draftReadFailed || cache.hasDamagedRecords)
                _hint('部分草稿暂时无法读取，请保留本机数据。'),
              if (drafts.isEmpty &&
                  !cache.draftReadFailed &&
                  !cache.hasDamagedRecords)
                _hint('没有等待上传的离线草稿。'),
              for (final (i, d) in drafts.indexed) ...[
                const PigcodeHairline(),
                ListTile(
                  key: ValueKey('kb-sync-draft-$i'),
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    d.relPath,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                  subtitle: Text(
                    '${_library(state, d.kbId)} · ${_time(d.queuedAtIso)}\n${d.lastError != null
                        ? "上次未完成，点开核对"
                        : state.syncingDrafts
                        ? "正在同步"
                        : "已保存在手机"}',
                  ),
                  trailing: const Icon(Icons.chevron_right, size: 18),
                  onTap: () => Navigator.of(context).push<void>(
                    MaterialPageRoute(builder: (_) => _DraftPreview(d)),
                  ),
                ),
              ],
              _title('冲突副本 · ${copies.length}'),
              _hint(
                copies.isEmpty
                    ? '主机原文有新修改时，手机会另存一份副本，保留双方内容。'
                    : '核对后可移除提示。原文和副本都会保留在主机上。',
              ),
              for (final (i, n) in copies.indexed) ...[
                const SizedBox(height: 12),
                const PigcodeHairline(),
                const SizedBox(height: 10),
                Text(n.conflictCopyRelPath),
                _hint('${_library(state, n.kbId)} · ${_time(n.createdAtIso)}'),
                _hint('原文   ${n.originalRelPath}'),
                Wrap(
                  children: [
                    TextButton(
                      key: ValueKey('kb-sync-copy-$i'),
                      onPressed: () => _open(n.kbId, n.conflictCopyRelPath),
                      child: const Text('打开副本'),
                    ),
                    TextButton(
                      key: ValueKey('kb-sync-original-$i'),
                      onPressed: () => _open(n.kbId, n.originalRelPath),
                      child: const Text('打开原文'),
                    ),
                    TextButton(
                      key: ValueKey('kb-sync-dismiss-$i'),
                      onPressed: () => ref
                          .read(kbProvider.notifier)
                          .dismissConflictCopyNotice(n),
                      child: const Text('已核对'),
                    ),
                  ],
                ),
              ],
            ] else ...[
              _title('可离线阅读的笔记'),
              _hint(
                '手机最多保留最近打开的 $kDefaultKbOfflineRecentNotesCap 篇笔记。这里只列出当前主机的本机副本。图片和附件可能仍需联网。',
              ),
              if (recent.isNotEmpty)
                Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton(
                    key: const ValueKey('kb-sync-clear'),
                    onPressed: busy ? null : _clear,
                    child: const Text('清理阅读缓存'),
                  ),
                ),
              for (final (i, n) in recent.indexed) ...[
                const PigcodeHairline(),
                ListTile(
                  key: ValueKey('kb-sync-read-$i'),
                  contentPadding: EdgeInsets.zero,
                  title: Text(n.relPath),
                  subtitle: _hint(
                    '${_library(state, n.kbId)} · ${_time(n.cachedAtIso)}',
                  ),
                  trailing: const Icon(Icons.chevron_right_rounded),
                  onTap: () => _open(n.kbId, n.relPath),
                ),
              ],
            ],
          ],
        ),
      ),
    );
  }
}

class _DraftPreview extends ConsumerWidget {
  const _DraftPreview(this.draft);
  final KbPendingDraft draft;
  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(kbProvider);
    if (state.hostId != draft.hostId) {
      return Scaffold(
        appBar: AppBar(),
        body: const Center(child: Text('已切换主机。')),
      );
    }
    final d = state.pendingDrafts[draft.key];
    if (d == null) {
      return Scaffold(
        appBar: AppBar(title: const Text('本机草稿')),
        body: const Center(child: Text('此草稿已离开待同步清单。请返回查看同步结果。')),
      );
    }
    final raw = d.rawContent ?? d.body ?? '';
    return Scaffold(
      appBar: AppBar(title: const Text('本机草稿')),
      body: SafeArea(
        child: ListView(
          padding: const EdgeInsets.all(20),
          children: [
            Text(
              d.relPath,
              style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w600),
            ),
            const SizedBox(height: 8),
            Text('${_library(state, d.kbId)} · 基于修订 ${d.baseRevision}'),
            Text('保存于 ${_time(d.queuedAtIso)}'),
            if (d.lastError != null)
              Text(
                d.lastError!,
                style: TextStyle(color: PigcodeColors.of(context).danger),
              ),
            const SizedBox(height: 12),
            if (raw.isNotEmpty)
              OutlinedButton.icon(
                key: const ValueKey('kb-sync-copy-text'),
                icon: const Icon(Icons.copy_outlined, size: 16),
                onPressed: () async {
                  await Clipboard.setData(ClipboardData(text: raw));
                  if (context.mounted) {
                    ScaffoldMessenger.of(context).showSnackBar(
                      const SnackBar(content: Text('已复制本机 Markdown。')),
                    );
                  }
                },
                label: const Text('复制 Markdown'),
              ),
            if (d.properties != null || d.noteType != null) ...[
              const Text('待提交的属性'),
              SelectableText(
                const JsonEncoder.withIndent('  ').convert({
                  ...?d.properties,
                  if (d.noteType != null) 'type': d.noteType,
                }),
              ),
            ],
            const SizedBox(height: 12),
            const PigcodeHairline(),
            const SizedBox(height: 16),
            SelectableText(raw, style: const TextStyle(height: 1.6)),
          ],
        ),
      ),
    );
  }
}
