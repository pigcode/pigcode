import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';

Future<void> _toggle(
  BuildContext context,
  WidgetRef ref,
  KbSavedSearch search,
) async {
  final book = ref.read(kbPersonalProvider);
  final ok = await book.toggleSearch(search);
  if (!context.mounted) return;
  final messenger = ScaffoldMessenger.maybeOf(context);
  messenger?.hideCurrentSnackBar();
  messenger?.showSnackBar(
    SnackBar(
      content: Text(
        !ok
            ? '本机存储异常，搜索条件尚未保存。'
            : book.pinned(search)
            ? '已固定到知识库侧栏'
            : '已取消固定',
      ),
      duration: const Duration(seconds: 2),
      action: ok ? null : SnackBarAction(label: '重试', onPressed: book.retry),
    ),
  );
}

class KbPinSearch extends ConsumerWidget {
  const KbPinSearch({super.key, required this.search});
  final KbSavedSearch search;
  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (!search.meaningful) return const SizedBox.shrink();
    final selected = ref.watch(
      kbPersonalProvider.select((b) => b.pinned(search)),
    );
    final c = PigcodeColors.of(context);
    return IconButton(
      key: ValueKey(search.tasks ? 'kb-tasks-pin' : 'kb-search-pin'),
      tooltip: selected ? '取消固定此搜索' : '固定此搜索到侧栏',
      onPressed: () => _toggle(context, ref, search),
      icon: Icon(
        selected ? Icons.push_pin_rounded : Icons.push_pin_outlined,
        size: 18,
        color: selected ? c.textPrimary : c.textSecondary,
      ),
    );
  }
}

class KbSearchShortcuts extends ConsumerStatefulWidget {
  const KbSearchShortcuts({
    super.key,
    required this.lib,
    required this.onSelect,
  });
  final KbSummary lib;
  final ValueChanged<KbSavedSearch> onSelect;
  @override
  ConsumerState<KbSearchShortcuts> createState() => _Shortcuts();
}

class _Shortcuts extends ConsumerState<KbSearchShortcuts> {
  bool _open = true;
  @override
  Widget build(BuildContext context) {
    final rows = ref.watch(kbPersonalProvider).searches(widget.lib).toList();
    if (rows.isEmpty) return const SizedBox.shrink();
    final c = PigcodeColors.of(context);
    return Column(
      children: [
        ListTile(
          key: const ValueKey('kb-pinned-section'),
          dense: true,
          visualDensity: VisualDensity.compact,
          title: Text(
            '已保存的搜索 · ${rows.length}',
            style: TextStyle(fontSize: 13, color: c.textSecondary),
          ),
          trailing: Icon(
            _open ? Icons.expand_more : Icons.chevron_right,
            size: 18,
            color: c.textSecondary,
          ),
          onTap: () => setState(() => _open = !_open),
        ),
        if (_open)
          for (final (i, entry) in rows.indexed)
            ListTile(
              key: ValueKey('kb-pinned-$i'),
              dense: true,
              minLeadingWidth: 18,
              horizontalTitleGap: 10,
              contentPadding: const EdgeInsets.only(left: 16, right: 4),
              leading: Icon(
                entry.tasks ? Icons.check_box_outlined : Icons.search,
                size: 18,
                color: c.textSecondary,
              ),
              title: Text(
                entry.label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 14, color: c.textPrimary),
              ),
              onTap: () => widget.onSelect(entry),
              trailing: IconButton(
                key: ValueKey('kb-unpin-$i'),
                tooltip: '取消固定 ${entry.label}',
                onPressed: () => _toggle(context, ref, entry),
                icon: Icon(
                  Icons.close_rounded,
                  size: 16,
                  color: c.textSecondary,
                ),
              ),
            ),
        const PigcodeHairline(indent: 16),
      ],
    );
  }
}
