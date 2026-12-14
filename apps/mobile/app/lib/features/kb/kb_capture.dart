import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';
import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';

/// Deliberately private to this application session and original library.
/// Hiding the sheet never silently sends unfinished text to a host.
class _Draft {
  _Draft({required this.tasks});
  bool tasks;
  String title = '';
  String body = '';
  bool saving = false;
  bool get empty => title.isEmpty && body.isEmpty;
}

final _drafts = Expando<Map<(HostId, KbId), _Draft>>('kb-capture');

Future<bool> showKbCapture(
  BuildContext context,
  WidgetRef ref, {
  bool tasks = false,
}) async {
  final library = ref.read(kbProvider).activeKb;
  if (library == null) {
    return false;
  }
  final owner = ref.read(kbProvider.notifier);
  final drafts = _drafts[owner] ??= {};
  final key = (library.hostId, library.id);
  final draft = drafts.putIfAbsent(key, () => _Draft(tasks: tasks));
  if (draft.saving) {
    return false;
  }
  if (draft.empty) {
    draft.tasks = tasks;
  }
  final path = await showModalBottomSheet<String>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    backgroundColor: PigcodeColors.of(context).canvas,
    builder: (_) => _Capture(lib: library, draft: draft),
  );
  if (draft.empty) {
    drafts.remove(key);
  }
  if (path == null || !context.mounted) {
    return false;
  }
  ScaffoldMessenger.maybeOf(
    context,
  )?.showSnackBar(SnackBar(content: Text('已保存到「$path」')));
  return true;
}

class _Capture extends ConsumerStatefulWidget {
  const _Capture({required this.lib, required this.draft});
  final KbSummary lib;
  final _Draft draft;
  @override
  ConsumerState<_Capture> createState() => _CaptureState();
}

class _CaptureState extends ConsumerState<_Capture> {
  late final _title = TextEditingController(text: widget.draft.title);
  late final _body = TextEditingController(text: widget.draft.body);
  final _focus = FocusNode();
  String? _error;
  bool _discard = false;
  @override
  void dispose() {
    _focus.dispose();
    _title.dispose();
    _body.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    final d = widget.draft;
    if (d.saving || _discard) {
      return;
    }
    if (d.body.trim().isEmpty) {
      setState(() => _error = '请输入要保存的内容。');
      _focus.requestFocus();
      return;
    }
    setState(() {
      d.saving = true;
      _error = null;
    });
    try {
      final path = await ref
          .read(kbProvider.notifier)
          .saveCapture(
            widget.lib,
            title: d.title,
            text: d.body,
            tasks: d.tasks,
          );
      d.body = '';
      d.title = '';
      if (mounted) {
        Navigator.pop(context, path);
      }
    } catch (e) {
      if (mounted) {
        setState(() => _error = e is StateError ? e.message : describeError(e));
      }
    } finally {
      d.saving = false;
      if (mounted) {
        setState(() {});
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final d = widget.draft;
    final state = ref.watch(kbProvider);
    final matches =
        state.activeKb?.hostId == widget.lib.hostId &&
        state.activeKbId == widget.lib.id;
    final folder = kbCaptureFolder(widget.lib);
    final target = '${widget.lib.name} / ${folder.isEmpty ? '根目录' : folder}';
    Widget mode(bool tasks) {
      final selected = tasks == d.tasks;
      return Semantics(
        selected: selected,
        child: TextButton(
          key: ValueKey(tasks ? 'kb-capture-task' : 'kb-capture-note'),
          style: TextButton.styleFrom(
            minimumSize: const Size(48, 36),
            foregroundColor: selected ? c.textPrimary : c.textSecondary,
            backgroundColor: selected ? c.selected : null,
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(8),
            ),
          ),
          onPressed: d.saving
              ? null
              : () {
                  setState(() => d.tasks = tasks);
                  _focus.requestFocus();
                },
          child: Text(tasks ? '待办' : '笔记'),
        ),
      );
    }

    return PopScope(
      canPop: !d.saving,
      child: Padding(
        padding: EdgeInsets.only(
          bottom: MediaQuery.viewInsetsOf(context).bottom,
        ),
        child: SafeArea(
          top: false,
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(16, 8, 16, 14),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        '快速记录',
                        style: TextStyle(
                          color: c.textPrimary,
                          fontSize: 16,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    mode(false),
                    mode(true),
                    IconButton(
                      key: const ValueKey('kb-capture-close'),
                      tooltip: '收起并保留草稿',
                      onPressed: d.saving ? null : () => Navigator.pop(context),
                      icon: const Icon(Icons.close_rounded, size: 20),
                    ),
                  ],
                ),
                const PigcodeHairline(),
                TextField(
                  key: const ValueKey('kb-capture-title'),
                  controller: _title,
                  readOnly: d.saving,
                  textInputAction: TextInputAction.next,
                  onSubmitted: (_) => _focus.requestFocus(),
                  onChanged: (s) => d.title = s,
                  style: const TextStyle(
                    fontWeight: FontWeight.w600,
                    fontSize: 16,
                  ),
                  decoration: const InputDecoration(
                    hintText: '标题（可选，默认取第一行）',
                    border: InputBorder.none,
                    focusedBorder: InputBorder.none,
                    enabledBorder: InputBorder.none,
                    contentPadding: EdgeInsets.symmetric(vertical: 12),
                    filled: false,
                  ),
                ),
                TextField(
                  key: const ValueKey('kb-capture-body'),
                  controller: _body,
                  focusNode: _focus,
                  autofocus: true,
                  minLines: 4,
                  maxLines: 8,
                  keyboardType: TextInputType.multiline,
                  readOnly: d.saving,
                  onChanged: (s) {
                    d.body = s;
                    if (_error != null) {
                      setState(() => _error = null);
                    }
                  },
                  decoration: InputDecoration(
                    hintText: d.tasks
                        ? '一行一项，保存为 Markdown 复选框…'
                        : '写下想法、链接或一段 Markdown…',
                    border: InputBorder.none,
                    focusedBorder: InputBorder.none,
                    enabledBorder: InputBorder.none,
                    contentPadding: const EdgeInsets.symmetric(vertical: 12),
                    filled: false,
                  ),
                ),
                const PigcodeHairline(),
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 9),
                  child: Row(
                    children: [
                      Icon(
                        Icons.folder_outlined,
                        size: 16,
                        color: c.textSecondary,
                      ),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          target,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 13,
                            color: c.textSecondary,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
                if (!matches || !state.isOnline || _error != null)
                  Text(
                    !matches
                        ? '知识库已切换。返回原知识库后再保存。'
                        : !state.isOnline
                        ? '离线中。内容会暂存在本机，恢复连接后请重新保存。'
                        : _error!,
                    style: TextStyle(color: c.danger, fontSize: 13),
                  ),
                if (_discard)
                  Wrap(
                    crossAxisAlignment: WrapCrossAlignment.center,
                    alignment: WrapAlignment.end,
                    children: [
                      const Text('丢弃尚未保存的内容？'),
                      TextButton(
                        onPressed: () => setState(() => _discard = false),
                        child: const Text('继续写'),
                      ),
                      TextButton(
                        onPressed: () {
                          d.body = '';
                          d.title = '';
                          Navigator.pop(context);
                        },
                        child: Text('丢弃', style: TextStyle(color: c.danger)),
                      ),
                    ],
                  )
                else
                  Row(
                    children: [
                      IconButton(
                        tooltip: '丢弃草稿',
                        onPressed: d.saving
                            ? null
                            : () => setState(() => _discard = true),
                        icon: Icon(
                          Icons.delete_outline,
                          size: 20,
                          color: c.textSecondary,
                        ),
                      ),
                      const Spacer(),
                      FilledButton(
                        key: const ValueKey('kb-capture-save'),
                        style: FilledButton.styleFrom(
                          backgroundColor: c.primaryBg,
                          foregroundColor: c.primaryFg,
                        ),
                        onPressed: d.saving || !matches || !state.isOnline
                            ? null
                            : _save,
                        child: Text(d.saving ? '保存中…' : '保存'),
                      ),
                    ],
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
