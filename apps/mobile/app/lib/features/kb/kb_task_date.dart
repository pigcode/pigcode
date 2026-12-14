import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

String kbIsoDay(DateTime date) => date.toIso8601String().substring(0, 10);
String kbDayLabel(String date, DateTime now) {
  if (date == kbIsoDay(now)) return '今天';
  if (date == kbIsoDay(DateTime(now.year, now.month, now.day + 1))) return '明天';
  final value = DateTime.tryParse(date);
  if (value == null || value.year != now.year) return date;
  return '${value.month} 月 ${value.day} 日';
}

final _anchor = RegExp(r' \^[\w-]+$');
final _suffix = RegExp(r'(?:^|\s)📅 (\d{4}-\d\d-\d\d)$');

({String label, String? dueDate}) kbReadTaskDate(String content) {
  final text = content.trimRight().replaceFirst(_anchor, '').trimRight();
  final match = _suffix.firstMatch(text);
  final date = match?.group(1);
  final parsed = date == null ? null : DateTime.tryParse(date);
  if (match != null && date != null && parsed != null) {
    if (parsed.year > 0 && kbIsoDay(parsed) == date) {
      return (label: text.substring(0, match.start).trimRight(), dueDate: date);
    }
  }
  return (label: text, dueDate: null);
}

String kbWithTaskDate(String line, String? date) {
  final text = line.trimRight().replaceFirst(_anchor, '').trimRight();
  final old = kbReadTaskDate(line).dueDate;
  if (old == date) return line;
  if (old == null) {
    return line.replaceRange(text.length, text.length, ' 📅 $date');
  }
  if (date != null) {
    return line.replaceRange(text.length - old.length, text.length, date);
  }
  return line.replaceRange(_suffix.firstMatch(text)!.start, text.length, '');
}

KbTaskListResult kbTaskPage({
  required List<KbTaskItem> items,
  required KbId kbId,
  required int offset,
  required int limit,
  required String today,
  bool? checked,
  String? due,
}) {
  bool isToday(KbTaskItem t) => !t.checked && t.dueDate == today;
  bool isOverdue(KbTaskItem t) =>
      !t.checked && t.dueDate != null && t.dueDate!.compareTo(today) < 0;
  final filtered = items
      .where(
        (item) => switch (due) {
          'today' => isToday(item),
          'overdue' => isOverdue(item),
          _ => checked == null || item.checked == checked,
        },
      )
      .toList();
  return KbTaskListResult(
    kbId: kbId,
    total: items.length,
    remaining: items.where((t) => !t.checked).length,
    dueToday: items.where(isToday).length,
    overdue: items.where(isOverdue).length,
    items: filtered.skip(offset).take(limit).toList(),
    nextOffset: offset + limit < filtered.length ? offset + limit : null,
  );
}
