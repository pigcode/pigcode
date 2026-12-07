import 'package:flutter/material.dart';

import '../../app/theme.dart';
import 'editor_controller.dart';

/// Floating/bottom completion bar for `[[` wikilinks and `/` slash commands (LP-4).
///
/// Automatically stays hidden during Chinese IME composing state (LP-1).
class KbCompletionBar extends StatelessWidget {
  const KbCompletionBar({
    super.key,
    required this.session,
    required this.onSelect,
    required this.onDismiss,
  });

  final CompletionSession session;
  final ValueChanged<CompletionItem> onSelect;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final isWiki = session.kind == CompletionKind.wikilink;
    final filterMs = (session.filterElapsedUs / 1000.0).toStringAsFixed(2);

    return Container(
      key: const ValueKey<String>('kb-completion-bar'),
      decoration: BoxDecoration(
        color: colors.elevated,
        border: Border(top: BorderSide(color: colors.hairline, width: 0.5)),
        boxShadow: <BoxShadow>[
          BoxShadow(
            color: Colors.black.withValues(alpha: colors.isDark ? 0.32 : 0.08),
            blurRadius: 12,
            offset: const Offset(0, -3),
          ),
        ],
      ),
      child: SafeArea(
        top: false,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 8, 8, 6),
              child: Row(
                children: <Widget>[
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: colors.field,
                      borderRadius: BorderRadius.circular(5),
                      border: Border.all(color: colors.hairline, width: 0.5),
                    ),
                    child: Text(
                      isWiki ? '[[ 双链补全' : '/ 斜杠命令',
                      style: TextStyle(
                        fontSize: 11,
                        fontWeight: FontWeight.w500,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      session.query.isEmpty
                          ? '输入关键字过滤 · ${filterMs}ms'
                          : '匹配「${session.query}」· ${session.items.length} 项 · ${filterMs}ms',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 11.5, color: colors.textMuted),
                    ),
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-completion-dismiss'),
                    onPressed: onDismiss,
                    icon: const Icon(Icons.close_rounded, size: 17),
                    visualDensity: VisualDensity.compact,
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(
                      minWidth: 28,
                      minHeight: 28,
                    ),
                  ),
                ],
              ),
            ),
            const PigcodeHairline(),
            if (session.items.isEmpty)
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 12,
                ),
                child: Text(
                  '无匹配候选，继续输入或关闭',
                  style: TextStyle(fontSize: 12.5, color: colors.textMuted),
                ),
              )
            else
              ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 176),
                child: ListView.separated(
                  shrinkWrap: true,
                  padding: const EdgeInsets.symmetric(vertical: 4),
                  itemCount: session.items.length,
                  separatorBuilder: (_, _) => const PigcodeHairline(indent: 14),
                  itemBuilder: (context, index) {
                    final item = session.items[index];
                    final selected = index == session.selectedIndex;
                    return InkWell(
                      key: ValueKey<String>('kb-completion-item-${item.id}'),
                      onTap: () => onSelect(item),
                      child: Container(
                        color: selected ? colors.selected : Colors.transparent,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 14,
                          vertical: 8,
                        ),
                        child: Row(
                          children: <Widget>[
                            Icon(
                              item.isSlash
                                  ? Icons.bolt_rounded
                                  : Icons.link_rounded,
                              size: 16,
                              color: selected
                                  ? colors.textPrimary
                                  : colors.textMuted,
                            ),
                            const SizedBox(width: 8),
                            Expanded(
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: <Widget>[
                                  Text(
                                    item.label,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      fontSize: 13.5,
                                      fontWeight: selected
                                          ? FontWeight.w600
                                          : FontWeight.w400,
                                      color: colors.textPrimary,
                                    ),
                                  ),
                                  Text(
                                    item.subtitle,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      fontSize: 11.5,
                                      color: colors.textMuted,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ],
                        ),
                      ),
                    );
                  },
                ),
              ),
          ],
        ),
      ),
    );
  }
}

/// Lightweight quick-action bar shown when tapping a wikilink in Live Preview
/// mode, offering direct Jump vs Edit raw syntax (LP-4).
class KbLinkActionBar extends StatelessWidget {
  const KbLinkActionBar({
    super.key,
    required this.prompt,
    required this.onJump,
    required this.onEdit,
    required this.onDismiss,
  });

  final LinkActionPrompt prompt;
  final VoidCallback onJump;
  final VoidCallback onEdit;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return Container(
      key: const ValueKey<String>('kb-link-action-bar'),
      padding: const EdgeInsets.fromLTRB(14, 8, 10, 8),
      decoration: BoxDecoration(
        color: colors.elevated,
        border: Border(top: BorderSide(color: colors.hairline, width: 0.5)),
      ),
      child: SafeArea(
        top: false,
        child: Row(
          children: <Widget>[
            Icon(Icons.link_rounded, size: 16, color: colors.textSecondary),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                prompt.link.target,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w500,
                  color: colors.textPrimary,
                ),
              ),
            ),
            TextButton(
              key: const ValueKey<String>('kb-link-action-edit'),
              onPressed: onEdit,
              child: const Text('编辑源码'),
            ),
            const SizedBox(width: 4),
            FilledButton(
              key: const ValueKey<String>('kb-link-action-jump'),
              onPressed: onJump,
              style: FilledButton.styleFrom(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 6,
                ),
                minimumSize: const Size(0, 32),
              ),
              child: const Text('跳转'),
            ),
            IconButton(
              onPressed: onDismiss,
              icon: const Icon(Icons.close_rounded, size: 16),
              visualDensity: VisualDensity.compact,
            ),
          ],
        ),
      ),
    );
  }
}
