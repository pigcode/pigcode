import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';
import '../../app/theme.dart';
import '../../state/kb.dart';
import '../../state/providers.dart' show clockProvider;

typedef KbDateChoice = ({String? value});

/// Calendar days follow the viewer's timezone and use local civil arithmetic.
/// The bottom sheet can be scrolled in landscape and with large system fonts.
Future<KbDateChoice?> kbChooseDeadline(
  BuildContext context,
  DateTime today,
  String? current,
) async {
  FocusScope.of(context).unfocus();
  final initial = current == null ? today : DateTime.tryParse(current) ?? today;
  var month = DateTime(initial.year, initial.month);
  return showModalBottomSheet<KbDateChoice>(
    context: context,
    useSafeArea: true,
    isScrollControlled: true,
    backgroundColor: PigcodeColors.of(context).canvas,
    builder: (context) => StatefulBuilder(
      builder: (context, update) {
        final c = PigcodeColors.of(context);
        void choose(DateTime? date) => Navigator.pop<KbDateChoice>(context, (
          value: date == null ? null : kbIsoDay(date),
        ));
        Widget preset(String key, String label, DateTime? date) => TextButton(
          key: ValueKey('kb-date-$key'),
          onPressed: () => choose(date),
          style: TextButton.styleFrom(
            foregroundColor: c.textPrimary,
            padding: const EdgeInsets.symmetric(horizontal: 10),
            minimumSize: const Size(48, 42),
          ),
          child: Text(label),
        );
        Widget page(int offset) => IconButton(
          tooltip: offset == 1 ? '下个月' : '上个月',
          icon: Icon(offset == 1 ? Icons.chevron_right : Icons.chevron_left),
          onPressed: () => update(() {
            final next = DateTime(month.year, month.month + offset);
            if (next.year > 0 && next.year <= 9999) month = next;
          }),
        );
        Widget cell(int i) {
          final day = DateTime(month.year, month.month, i + 2 - month.weekday);
          final date = kbIsoDay(day);
          final selected = current == date;
          final now = kbIsoDay(today) == date;
          return Expanded(
            child: Semantics(
              label: date,
              selected: selected,
              button: true,
              child: InkWell(
                key: ValueKey('kb-date-$date'),
                borderRadius: BorderRadius.circular(9),
                onTap: day.year <= 0 || day.year > 9999
                    ? null
                    : () => choose(day),
                child: Container(
                  margin: const EdgeInsets.all(1),
                  constraints: const BoxConstraints(minHeight: 40),
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(9),
                    color: selected ? c.primaryBg : null,
                    border: now ? Border.all(color: c.textSecondary) : null,
                  ),
                  child: Text(
                    day.day.toString(),
                    style: TextStyle(
                      color: selected
                          ? c.primaryFg
                          : day.month == month.month
                          ? c.textPrimary
                          : c.textMuted,
                      fontWeight: now || selected
                          ? FontWeight.w600
                          : FontWeight.w400,
                    ),
                  ),
                ),
              ),
            ),
          );
        }

        return SafeArea(
          top: false,
          child: SingleChildScrollView(
            child: Center(
              child: Container(
                constraints: const BoxConstraints(maxWidth: 448),
                padding: const EdgeInsets.fromLTRB(14, 12, 14, 10),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Text(
                            '${month.year} 年 ${month.month} 月',
                            style: TextStyle(
                              fontWeight: FontWeight.w600,
                              fontSize: 16,
                              color: c.textPrimary,
                            ),
                          ),
                        ),
                        page(-1),
                        page(1),
                        IconButton(
                          tooltip: '取消',
                          onPressed: () => Navigator.pop(context),
                          icon: const Icon(Icons.close_rounded, size: 20),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    Row(
                      children: [
                        for (final name in '一二三四五六日'.split(''))
                          Expanded(
                            child: Center(
                              child: Text(
                                name,
                                style: TextStyle(
                                  fontSize: 12,
                                  color: c.textSecondary,
                                ),
                              ),
                            ),
                          ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    for (
                      var row = 0;
                      row <
                          (month.weekday -
                                  1 +
                                  DateTime(month.year, month.month + 1, 0).day +
                                  6) ~/
                              7;
                      row++
                    )
                      Row(
                        children: [
                          for (var col = 0; col < 7; col++) cell(row * 7 + col),
                        ],
                      ),
                    const SizedBox(height: 6),
                    const PigcodeHairline(),
                    Wrap(
                      spacing: 6,
                      children: [
                        preset('today', '今天', today),
                        preset(
                          'tomorrow',
                          '明天',
                          DateTime(today.year, today.month, today.day + 1),
                        ),
                        preset(
                          'week',
                          '一周后',
                          DateTime(today.year, today.month, today.day + 7),
                        ),
                        if (current != null) preset('clear', '清除', null),
                      ],
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
      },
    ),
  );
}

class KbTaskReminder extends ConsumerStatefulWidget {
  const KbTaskReminder({super.key, required this.lib, required this.onOpen});
  final KbSummary lib;
  final ValueChanged<KbSavedSearch> onOpen;
  @override
  ConsumerState<KbTaskReminder> createState() => _ReminderState();
}

class _ReminderState extends ConsumerState<KbTaskReminder>
    with WidgetsBindingObserver {
  int _generation = 0;
  int _today = 0, _overdue = 0;
  Timer? _midnight, _refresh;
  String get _day => kbIsoDay(ref.read(clockProvider)());

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _schedule();
  }

  @override
  void didUpdateWidget(KbTaskReminder oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.lib.hostId != widget.lib.hostId ||
        oldWidget.lib.id != widget.lib.id) {
      _today = 0;
      _overdue = 0;
      _schedule();
    }
  }

  @override
  void dispose() {
    _midnight?.cancel();
    _refresh?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _schedule();
  }

  void _schedule() {
    final id = ++_generation;
    _refresh?.cancel();
    _refresh = Timer(Duration.zero, () => unawaited(_load(id)));
  }

  Future<void> _load(int id) async {
    final lib = widget.lib;
    final book = ref.read(kbPersonalProvider);
    await book.ready;
    if (!mounted || id != _generation) return;
    _midnight?.cancel();
    if (!book.reminds(lib)) return;
    final now = ref.read(clockProvider)();
    final nextDay = DateTime(now.year, now.month, now.day + 1);
    _midnight = Timer(
      nextDay.difference(now) + const Duration(seconds: 1),
      _schedule,
    );
    if (!book.reminds(lib, day: _day)) return;
    try {
      final result = await ref
          .read(kbProvider.notifier)
          .queryTasks(lib, checked: false, limit: 1);
      if (!mounted || id != _generation) return;
      setState(() {
        _today = result.dueToday ?? 0;
        _overdue = result.overdue ?? 0;
      });
    } catch (_) {
      if (mounted && id == _generation) {
        setState(() {
          _today = 0;
          _overdue = 0;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final lib = widget.lib;
    ref.listen(kbProvider, (prev, next) {
      if (!identical(prev?.treeNodes, next.treeNodes) ||
          prev?.isOnline != next.isOnline) {
        _schedule();
      }
    });
    ref.listen(
      kbPersonalProvider.select((book) => book.reminds(lib)),
      (_, _) => _schedule(),
    );
    final show = ref.watch(
      kbPersonalProvider.select((book) => book.reminds(lib, day: _day)),
    );
    if (!show || _today + _overdue == 0) return const SizedBox.shrink();
    final c = PigcodeColors.of(context);
    Widget entry(String due, String label, Color color) => TextButton(
      key: ValueKey('kb-reminder-$due'),
      style: TextButton.styleFrom(foregroundColor: color),
      onPressed: () => widget.onOpen(
        KbSavedSearch(
          host: lib.hostId,
          kb: lib.id,
          text: '',
          tasks: true,
          checked: false,
          due: due,
        ),
      ),
      child: Text(label),
    );
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 10),
      child: Row(
        children: [
          if (_overdue > 0) entry('overdue', '逾期 $_overdue', c.danger),
          if (_today > 0) entry('today', '今天 $_today', c.textPrimary),
          const Spacer(),
          IconButton(
            key: const ValueKey('kb-reminder-dismiss'),
            tooltip: '今天不再提醒',
            onPressed: () =>
                ref.read(kbPersonalProvider).dismissReminder(lib, _day),
            icon: Icon(Icons.close_rounded, size: 18, color: c.textSecondary),
          ),
        ],
      ),
    );
  }
}
