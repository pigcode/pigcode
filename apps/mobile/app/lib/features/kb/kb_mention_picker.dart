import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/providers.dart';

/// Opens a clean monochrome bottom sheet allowing the user to pick a Knowledge
/// Base entity (`@note:`, `@kb:`, `@folder:`, `@tag:`, `@type:`) to attach to
/// the Thread Composer.
Future<KbMentionRef?> showKbMentionPickerSheet(
  BuildContext context, {
  required HostId? hostId,
  required ProjectId? projectId,
}) {
  return showModalBottomSheet<KbMentionRef?>(
    context: context,
    isScrollControlled: true,
    builder: (_) => _KbMentionPickerSheet(hostId: hostId, projectId: projectId),
  );
}

/// Quiet removable chip strip shown directly above the Thread Composer whenever
/// structured KB `@` mentions are staged.
class StagedKbMentionsStrip extends StatelessWidget {
  const StagedKbMentionsStrip({
    super.key,
    required this.mentions,
    required this.onRemove,
  });

  final List<KbMentionRef> mentions;
  final ValueChanged<KbMentionRef> onRemove;

  @override
  Widget build(BuildContext context) {
    if (mentions.isEmpty) {
      return const SizedBox.shrink();
    }
    final colors = PigcodeColors.of(context);
    return Padding(
      key: const ValueKey<String>('thread-staged-kb-mentions'),
      padding: const EdgeInsets.fromLTRB(14, 6, 14, 0),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: Row(
          children: <Widget>[
            for (var i = 0; i < mentions.length; i++) ...<Widget>[
              if (i > 0) const SizedBox(width: 6),
              Container(
                key: ValueKey<String>('kb-staged-mention-$i'),
                padding: const EdgeInsets.fromLTRB(9, 4, 5, 4),
                decoration: BoxDecoration(
                  color: colors.field,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: colors.hairline, width: 0.5),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Icon(
                      _mentionIcon(mentions[i].kind),
                      size: 13.5,
                      color: colors.textSecondary,
                    ),
                    const SizedBox(width: 4),
                    Text(
                      mentions[i].chipLabel,
                      style: TextStyle(fontSize: 12, color: colors.textPrimary),
                    ),
                    const SizedBox(width: 2),
                    InkWell(
                      key: ValueKey<String>('kb-staged-mention-remove-$i'),
                      onTap: () => onRemove(mentions[i]),
                      borderRadius: BorderRadius.circular(999),
                      child: Padding(
                        padding: const EdgeInsets.all(2),
                        child: Icon(
                          Icons.close_rounded,
                          size: 13,
                          color: colors.textMuted,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

IconData _mentionIcon(KbMentionKind kind) => switch (kind) {
  KbMentionKind.kb => Icons.library_books_outlined,
  KbMentionKind.note => Icons.description_outlined,
  KbMentionKind.folder => Icons.folder_outlined,
  KbMentionKind.tag => Icons.tag_rounded,
  KbMentionKind.type => Icons.schema_outlined,
};

class _KbMentionPickerSheet extends ConsumerStatefulWidget {
  const _KbMentionPickerSheet({required this.hostId, required this.projectId});

  final HostId? hostId;
  final ProjectId? projectId;

  @override
  ConsumerState<_KbMentionPickerSheet> createState() =>
      _KbMentionPickerSheetState();
}

class _KbMentionPickerSheetState extends ConsumerState<_KbMentionPickerSheet> {
  KbMentionKind _kind = KbMentionKind.note;
  KbId? _selectedLibrary;
  List<KbTreeNode>? _otherTree;
  bool _loading = false;
  bool _failed = false;
  int _generation = 0;

  Future<void> _chooseLibrary(KbId id) async {
    final generation = ++_generation;
    final useActive = ref.read(kbProvider).activeKbId == id;
    setState(() {
      _selectedLibrary = useActive ? null : id;
      _otherTree = null;
      _loading = !useActive;
      _failed = false;
    });
    if (useActive) return;
    try {
      final tree = await ref
          .read(kbProvider.notifier)
          .mentionTree(id, widget.hostId, widget.projectId);
      if (mounted && generation == _generation) {
        setState(() {
          _otherTree = tree;
          _loading = false;
        });
      }
    } catch (_) {
      if (mounted && generation == _generation) {
        setState(() {
          _failed = true;
          _loading = false;
        });
      }
    }
  }

  final TextEditingController _queryController = TextEditingController();

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      final kbState = ref.read(kbProvider);
      if (kbState.kbs.isEmpty && kbState.isOnline) {
        unawaited(ref.read(kbProvider.notifier).refreshKbs());
      }
    });
  }

  @override
  void dispose() {
    _queryController.dispose();
    super.dispose();
  }

  List<KbMentionRef> _buildCandidates(KbState kbState) {
    bool visible(KbId id) =>
        kbState.canMention(id, widget.hostId, widget.projectId);
    final current = _kind == KbMentionKind.note
        ? _selectedLibrary ?? kbState.activeKbId
        : kbState.activeKbId;
    final activeKbId = current != null && visible(current) ? current : null;
    final q = _queryController.text.trim().toLowerCase();
    final items = <KbMentionRef>[];

    switch (_kind) {
      case KbMentionKind.kb:
        for (final kb in kbState.kbs) {
          if (!visible(kb.id)) continue;
          items.add(KbMentionRef.kb(kbId: kb.id, name: kb.name));
        }
      case KbMentionKind.note:
        if (activeKbId != null) {
          void walk(List<KbTreeNode> nodes) {
            for (final n in nodes) {
              if (n.kind == KbTreeNodeKind.note) {
                items.add(
                  KbMentionRef.note(
                    kbId: activeKbId,
                    relPath: n.relPath,
                    noteKey: n.noteKey,
                    contentSha256: n.contentSha256,
                    label: kbFilenameStem(n.relPath),
                  ),
                );
              }
              if (n.children.isNotEmpty) {
                walk(n.children);
              }
            }
          }

          walk(
            _selectedLibrary == null
                ? kbState.treeNodes
                : (_otherTree ?? const []),
          );
        }
      case KbMentionKind.folder:
        if (activeKbId != null) {
          for (final folder in kbState.folderPaths) {
            items.add(
              KbMentionRef.folder(kbId: activeKbId, folderPath: folder),
            );
          }
        }
      case KbMentionKind.tag:
        if (activeKbId != null) {
          final tags = kbState.tagCounts.keys.toList()..sort();
          for (final tag in tags) {
            items.add(KbMentionRef.tag(kbId: activeKbId, tag: tag));
          }
        }
      case KbMentionKind.type:
        if (activeKbId != null) {
          for (final t in kbState.noteTypes) {
            items.add(
              KbMentionRef.type(kbId: activeKbId, slug: t.slug, name: t.name),
            );
          }
        }
    }

    final libraries = {
      for (final kb in kbState.kbs)
        if (visible(kb.id)) kb.id: kb,
    };
    return [
      for (final item in items)
        if (libraries[item.kbId] case final kb?)
          if (q.isEmpty ||
              item.label.toLowerCase().contains(q) ||
              item.value.toLowerCase().contains(q) ||
              kb.name.toLowerCase().contains(q))
            item.inLibrary(kb),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final candidates = _buildCandidates(kbState);
    final host =
        ref.watch(connectionProvider.select((c) => c.activeHostName)) ??
        widget.hostId ??
        '';
    final libraries = kbState.kbs
        .where(
          (kb) => kbState.canMention(kb.id, widget.hostId, widget.projectId),
        )
        .toList();
    final chosen = _selectedLibrary ?? kbState.activeKbId;

    return SafeArea(
      top: false,
      child: Padding(
        key: const ValueKey<String>('kb-mention-picker-sheet'),
        padding: EdgeInsets.only(
          bottom: MediaQuery.viewInsetsOf(context).bottom,
        ),
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.72,
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 14, 12, 8),
                child: Row(
                  children: <Widget>[
                    Text(
                      '引用知识库上下文',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    IconButton(
                      onPressed: () => Navigator.of(context).pop(),
                      icon: Icon(
                        Icons.close_rounded,
                        size: 19,
                        color: colors.textMuted,
                      ),
                      visualDensity: VisualDensity.compact,
                    ),
                  ],
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                child: PigcodeInlineChoiceBar<KbMentionKind>(
                  key: const ValueKey<String>('kb-mention-kind-bar'),
                  selected: _kind,
                  onChanged: (next) => setState(() => _kind = next),
                  options:
                      const <
                        ({KbMentionKind value, String label, IconData? icon})
                      >[
                        (value: KbMentionKind.note, label: '笔记', icon: null),
                        (value: KbMentionKind.kb, label: '知识库', icon: null),
                        (value: KbMentionKind.folder, label: '目录', icon: null),
                        (value: KbMentionKind.tag, label: '标签', icon: null),
                        (value: KbMentionKind.type, label: '类型', icon: null),
                      ],
                ),
              ),
              if (_kind == KbMentionKind.note && libraries.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.fromLTRB(20, 0, 16, 4),
                  child: DropdownButton<KbId>(
                    key: const ValueKey('kb-mention-library'),
                    value: libraries.any((k) => k.id == chosen) ? chosen : null,
                    isExpanded: true,
                    isDense: true,
                    hint: const Text('选择可用的知识库'),
                    items: [
                      for (final kb in libraries)
                        DropdownMenuItem(
                          value: kb.id,
                          child: Text(
                            '$host · ${kb.name}',
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                    ],
                    onChanged: (id) {
                      if (id != null) unawaited(_chooseLibrary(id));
                    },
                  ),
                ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                child: TextField(
                  key: const ValueKey<String>('kb-mention-search-input'),
                  controller: _queryController,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    hintText: '过滤笔记、标签或知识库…',
                    isDense: true,
                    prefixIcon: Icon(Icons.search_rounded, size: 18),
                  ),
                ),
              ),
              const PigcodeHairline(),
              if (_kind == KbMentionKind.note && _loading)
                const LinearProgressIndicator()
              else if (_kind == KbMentionKind.note &&
                  _failed &&
                  _selectedLibrary != null)
                TextButton(
                  onPressed: () => _chooseLibrary(_selectedLibrary!),
                  child: const Text('读取失败，重试'),
                )
              else if (candidates.isEmpty)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 28),
                  child: Text(
                    _kind != KbMentionKind.kb &&
                            kbState.activeKbId != null &&
                            !kbState.canMention(
                              kbState.activeKbId!,
                              widget.hostId,
                              widget.projectId,
                            )
                        ? '当前项目未挂载此知识库，请切换知识库或在桌面端挂载。'
                        : '暂无可引用项',
                    textAlign: TextAlign.center,
                    style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                  ),
                )
              else
                Flexible(
                  child: ListView.separated(
                    shrinkWrap: true,
                    itemCount: candidates.length,
                    separatorBuilder: (_, _) =>
                        const PigcodeHairline(indent: 52),
                    itemBuilder: (_, idx) {
                      final item = candidates[idx];
                      return ListTile(
                        key: ValueKey<String>('kb-mention-item-${item.token}'),
                        dense: true,
                        leading: Icon(
                          _mentionIcon(item.kind),
                          size: 18,
                          color: colors.textMuted,
                        ),
                        title: Text(
                          item.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 14,
                            color: colors.textPrimary,
                          ),
                        ),
                        subtitle: Text(
                          '$host · ${item.location}',
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 11.5,
                            color: colors.textMuted,
                          ),
                        ),
                        onTap: () => Navigator.of(context).pop(item),
                      );
                    },
                  ),
                ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
  }
}
