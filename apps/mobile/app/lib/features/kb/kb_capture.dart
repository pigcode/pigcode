import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';
import '../../state/providers.dart' show clockProvider;
import 'kb_deadline.dart';

Future<bool> showKbCapture(
  BuildContext context,
  WidgetRef ref, {
  bool tasks = false,
}) async {
  final lib = ref.read(kbProvider).activeKb;
  if (lib == null) return false;
  final book = ref.read(kbPersonalProvider);
  await book.ready;
  if (!context.mounted) return false;
  final active = ref.read(kbProvider).activeKb;
  if (active?.id != lib.id ||
      active?.hostId != lib.hostId ||
      !book.beginEditing(lib)) {
    return false;
  }
  try {
    final path = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      backgroundColor: PigcodeColors.of(context).canvas,
      builder: (_) =>
          _Capture(lib: lib, initial: book.draft(lib), tasks: tasks),
    );
    final saved = await book.flush();
    if (!context.mounted) return path != null;
    final feedback = path != null
        ? '已保存到「$path」'
        : !saved && book.draft(lib) != null
        ? '草稿仍在内存中，请重新打开并重试保存。'
        : null;
    if (feedback != null) {
      ScaffoldMessenger.maybeOf(
        context,
      )?.showSnackBar(SnackBar(content: Text(feedback)));
    }
    return path != null;
  } finally {
    book.endEditing(lib);
  }
}

/// Running while the original library is active is enough to check for a
/// previous receipt. Merely reopening the app never publishes user text.
class KbResumeCapture extends ConsumerStatefulWidget {
  const KbResumeCapture({super.key, required this.lib, required this.online});
  final KbSummary lib;
  final bool online;
  @override
  ConsumerState<KbResumeCapture> createState() => _ResumeState();
}

class _ResumeState extends ConsumerState<KbResumeCapture> {
  String? _probed;
  @override
  Widget build(BuildContext context) {
    final lib = widget.lib;
    final (exists, token, failed) = ref.watch(
      kbPersonalProvider.select((book) {
        final draft = book.draft(lib);
        return (
          draft != null,
          draft?.submitted == true ? draft?.token : null,
          book.error != null,
        );
      }),
    );
    if (!widget.online) {
      _probed = null;
    }
    if (widget.online && token != null && token != _probed) {
      _probed = token;
      WidgetsBinding.instance.addPostFrameCallback((_) async {
        if (!mounted) return;
        final path = await ref.read(kbProvider.notifier).reconcileCapture(lib);
        if (context.mounted && path != null) {
          ScaffoldMessenger.maybeOf(
            context,
          )?.showSnackBar(SnackBar(content: Text('已确认上次的记录保存在「$path」')));
        }
      });
    }
    if (!exists) return const SizedBox.shrink();
    final c = PigcodeColors.of(context);
    return ListTile(
      key: const ValueKey('kb-resume-capture'),
      dense: true,
      leading: Icon(
        Icons.edit_outlined,
        size: 18,
        color: failed ? c.danger : c.textSecondary,
      ),
      minLeadingWidth: 16,
      horizontalTitleGap: 10,
      title: Text(
        failed ? '继续记录 · 尚未保存' : '继续上次记录',
        style: TextStyle(
          fontSize: 14,
          color: failed ? c.danger : c.textPrimary,
        ),
      ),
      trailing: Icon(Icons.chevron_right, size: 18, color: c.textSecondary),
      onTap: () => showKbCapture(context, ref),
    );
  }
}

class _Capture extends ConsumerStatefulWidget {
  const _Capture({
    required this.lib,
    required this.initial,
    required this.tasks,
  });
  final KbSummary lib;
  final KbQuickDraft? initial;
  final bool tasks;
  @override
  ConsumerState<_Capture> createState() => _CaptureState();
}

class _CaptureState extends ConsumerState<_Capture> {
  final _focus = FocusNode();
  late final _title = TextEditingController(text: widget.initial?.title);
  late final _body = _bodyController();
  late String? _date = widget.initial?.dueDate;
  late bool _tasks = widget.initial?.tasks ?? widget.tasks;
  bool _saving = false, _discard = false, _wasComposing = false;
  String? _error;
  TextEditingController _bodyController() {
    final draft = widget.initial;
    if (draft == null) return TextEditingController();
    int safe(int index) {
      final offset = index.clamp(0, draft.body.length);
      if (offset > 0 &&
          offset < draft.body.length &&
          draft.body.codeUnitAt(offset) & 0xfc00 == 0xdc00) {
        return offset - 1;
      }
      return offset;
    }

    return TextEditingController.fromValue(
      TextEditingValue(
        text: draft.body,
        selection: TextSelection(
          baseOffset: safe(draft.anchor),
          extentOffset: safe(draft.focus),
        ),
      ),
    );
  }

  @override
  void initState() {
    super.initState();
    _body.addListener(_selectionChanged);
    _title.addListener(_selectionChanged);
  }

  void _selectionChanged() {
    if (_saving) return;
    scheduleMicrotask(() {
      if (!mounted || _saving) return;
      if (_composing != _wasComposing) {
        setState(() => _wasComposing = _composing);
      }
      _snapshot();
    });
  }

  bool get _composing =>
      !_body.value.composing.isCollapsed || !_title.value.composing.isCollapsed;
  void _snapshot({bool submit = false}) {
    if (_composing || _saving) return;
    if (_error != null) setState(() => _error = null);
    final selection = _body.selection;
    ref
        .read(kbPersonalProvider)
        .edit(
          widget.lib,
          title: _title.text,
          body: _body.text,
          tasks: _tasks,
          dueDate: _date,
          anchor: selection.isValid ? selection.baseOffset : _body.text.length,
          focus: selection.isValid ? selection.extentOffset : _body.text.length,
          submit: submit,
        );
  }

  @override
  void dispose() {
    _focus.dispose();
    _title.dispose();
    _body.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    if (_saving || _discard) return;
    if (_composing) {
      setState(() => _error = '请先完成输入法选词。');
      return;
    }
    if (_body.text.trim().isEmpty) {
      setState(() => _error = '请输入要保存的内容。');
      _focus.requestFocus();
      return;
    }
    final book = ref.read(kbPersonalProvider);
    final notifier = ref.read(kbProvider.notifier);
    _snapshot();
    final direct = book.error != null;
    final firstAttempt = book.draft(widget.lib)?.submitted != true;
    _snapshot(submit: true);
    final draft = book.draft(widget.lib)!;
    setState(() {
      _saving = true;
      _error = null;
    });
    bool done = false;
    try {
      final committed = await book.flush();
      if (!mounted) return;
      if (!committed && book.autosave && !direct) {
        throw StateError('尚未提交，请先重试本机保存或选择直接存入。');
      }
      final path = await notifier.saveCapture(
        widget.lib,
        title: draft.title,
        text: draft.body,
        tasks: draft.tasks,
        captureId: draft.token,
        firstAttempt: firstAttempt,
        dueDate: draft.dueDate,
      );
      await book.forget(widget.lib, draft.token, confirmed: true);
      done = true;
      if (mounted) Navigator.pop(context, path);
    } catch (e) {
      if (mounted) {
        setState(() => _error = e is StateError ? e.message : describeError(e));
      }
    } finally {
      if (mounted && !done) setState(() => _saving = false);
    }
  }

  Future<void> _drop() async {
    if (_saving) return;
    setState(() => _saving = true);
    final book = ref.read(kbPersonalProvider);
    final draft = book.draft(widget.lib);
    final ok = draft == null || await book.forget(widget.lib, draft.token);
    if (!mounted) return;
    if (ok) {
      Navigator.pop(context);
      return;
    }
    setState(() {
      _saving = false;
      _discard = false;
      _error = '丢弃失败，仍保留原草稿。';
    });
  }

  Future<void> _configure() async {
    final book = ref.read(kbPersonalProvider);
    final enabled = book.autosave;
    final consent = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(enabled ? '关闭草稿自动保存？' : '开启草稿自动保存？'),
        content: Text(
          enabled && book.draftCount == 0
              ? '关闭后，这台手机上的快速记录草稿只保留到退出应用。'
              : enabled
              ? '将移除手机上已保存的 ${book.draftCount} 份快速记录草稿。当前会话仍可编辑，退出后无法恢复。'
              : '所有知识库的快速记录草稿将加密保存在这台手机上。点「存入知识库」后才会写入笔记。',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('取消'),
          ),
          TextButton(
            key: const ValueKey('kb-capture-toggle-confirm'),
            onPressed: () => Navigator.pop(context, true),
            child: Text(enabled ? '确认关闭' : '开启'),
          ),
        ],
      ),
    );
    if (consent == true && mounted) await book.setAutosave(!enabled);
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final book = ref.watch(kbPersonalProvider);
    final draft = book.draft(widget.lib);
    final status = _composing
        ? '等待输入法确认'
        : !book.autosave
        ? '仅本次会话'
        : book.busy
        ? '正在保存草稿…'
        : draft == null
        ? '本机自动保存'
        : book.recovered(widget.lib)
        ? '已恢复本机草稿'
        : '草稿已保存在本机';
    final state = ref.watch(kbProvider);
    final matches =
        state.activeKb?.hostId == widget.lib.hostId &&
        state.activeKbId == widget.lib.id;
    final folder = kbCaptureFolder(widget.lib);
    final target = '${widget.lib.name} / ${folder.isEmpty ? '根目录' : folder}';
    Widget mode(bool tasks) {
      final selected = tasks == _tasks;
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
          onPressed: _saving
              ? null
              : () {
                  setState(() => _tasks = tasks);
                  _snapshot();
                  _focus.requestFocus();
                },
          child: Text(tasks ? '待办' : '笔记'),
        ),
      );
    }

    return PopScope(
      canPop: !_saving && !_composing,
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
                      onPressed: _saving
                          ? null
                          : () {
                              if (_composing) {
                                setState(() => _error = '请先完成输入法选词。');
                                return;
                              }
                              _snapshot();
                              Navigator.pop(context);
                            },
                      icon: const Icon(Icons.close_rounded, size: 20),
                    ),
                  ],
                ),
                const PigcodeHairline(),
                TextField(
                  key: const ValueKey('kb-capture-title'),
                  controller: _title,
                  readOnly: _saving,
                  textInputAction: TextInputAction.next,
                  onSubmitted: (_) => _focus.requestFocus(),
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
                  readOnly: _saving,
                  decoration: InputDecoration(
                    hintText: _tasks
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
                      if (_tasks)
                        TextButton.icon(
                          key: const ValueKey('kb-capture-date'),
                          icon: const Icon(
                            Icons.calendar_today_outlined,
                            size: 15,
                          ),
                          style: TextButton.styleFrom(
                            foregroundColor: c.textSecondary,
                          ),
                          label: Text(
                            _date == null
                                ? '到期日'
                                : kbDayLabel(_date!, ref.read(clockProvider)()),
                          ),
                          onPressed: _saving
                              ? null
                              : () async {
                                  final pick = await kbChooseDeadline(
                                    context,
                                    ref.read(clockProvider)(),
                                    _date,
                                  );
                                  if (pick == null || !mounted) return;
                                  setState(() => _date = pick.value);
                                  _snapshot();
                                },
                        ),
                    ],
                  ),
                ),
                if (book.error case final message?)
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          message,
                          style: TextStyle(fontSize: 13, color: c.danger),
                        ),
                      ),
                      if (book.canWrite)
                        TextButton(
                          key: const ValueKey('kb-capture-retry'),
                          onPressed: _saving ? null : book.retry,
                          child: const Text('重试'),
                        ),
                    ],
                  ),
                if (!matches || !state.isOnline || _error != null)
                  Text(
                    !matches
                        ? '知识库已切换。返回原知识库后再保存。'
                        : !state.isOnline
                        ? '离线中，恢复连接后请重新保存。'
                        : _error!,
                    style: TextStyle(color: c.danger, fontSize: 13),
                  ),
                if (_discard)
                  Wrap(
                    crossAxisAlignment: WrapCrossAlignment.center,
                    alignment: WrapAlignment.end,
                    children: [
                      const Text('丢弃这份草稿？'),
                      TextButton(
                        onPressed: () => setState(() => _discard = false),
                        child: const Text('继续写'),
                      ),
                      TextButton(
                        key: const ValueKey('kb-capture-discard-confirm'),
                        onPressed: _saving ? null : _drop,
                        child: Text('丢弃', style: TextStyle(color: c.danger)),
                      ),
                    ],
                  )
                else
                  Row(
                    children: [
                      IconButton(
                        key: const ValueKey('kb-capture-discard'),
                        tooltip: '丢弃草稿',
                        onPressed: _saving
                            ? null
                            : () => setState(() => _discard = true),
                        icon: Icon(
                          Icons.delete_outline,
                          size: 20,
                          color: c.textSecondary,
                        ),
                      ),
                      Expanded(
                        child: Align(
                          alignment: Alignment.centerLeft,
                          child: TextButton(
                            key: const ValueKey('kb-capture-auto-settings'),
                            onPressed: _saving || !book.canWrite
                                ? null
                                : _configure,
                            style: TextButton.styleFrom(
                              foregroundColor: c.textSecondary,
                              padding: const EdgeInsets.symmetric(
                                horizontal: 4,
                              ),
                            ),
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                Flexible(
                                  child: Text(
                                    book.error != null ? '本机存储异常' : status,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: const TextStyle(fontSize: 12),
                                  ),
                                ),
                                if (book.canWrite)
                                  const Icon(
                                    Icons.expand_more_rounded,
                                    size: 15,
                                  ),
                              ],
                            ),
                          ),
                        ),
                      ),
                      FilledButton(
                        key: const ValueKey('kb-capture-save'),
                        style: FilledButton.styleFrom(
                          backgroundColor: c.primaryBg,
                          foregroundColor: c.primaryFg,
                        ),
                        onPressed: _saving || !matches || !state.isOnline
                            ? null
                            : _save,
                        child: Text(
                          _saving
                              ? '保存中…'
                              : book.error != null
                              ? '直接存入'
                              : '存入知识库',
                        ),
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
