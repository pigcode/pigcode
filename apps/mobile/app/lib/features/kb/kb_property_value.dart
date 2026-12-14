import 'dart:convert';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

/// User-facing edits use a comma list only when each item round-trips intact.
String kbPropertyText(Object? value) {
  if (value == null) return '';
  if (value is Map) return jsonEncode(value);
  if (value is List) {
    if (value.every(
      (e) => e is String && e.trim() == e && !e.contains(RegExp('[,，\\n]')),
    )) {
      return value.join(', ');
    }
    return jsonEncode(value);
  }
  return value.toString();
}

Object? kbPropertyFromText(
  String key,
  String input, {
  Object? original,
  KbFieldDef? field,
}) {
  if (original != null && input == kbPropertyText(original)) return original;
  final text = input.trim();
  if (text.isEmpty) return null;
  final textList =
      key == 'tags' ||
      key == 'aliases' ||
      field?.kind == KbFieldKind.multiSelect;
  if (textList || field?.multiple == true || original is List) {
    if (text.startsWith('[')) {
      final list = _decode(text);
      if (list is! List || (textList && list.any((e) => e is! String))) {
        throw const FormatException('列表格式有误，请检查各项和引号');
      }
      return list;
    }
    if (original is List && original.any((e) => e is! String)) {
      throw const FormatException('请按原有的数组格式编辑');
    }
    return text
        .split(RegExp('[,，]'))
        .map((e) => e.trim())
        .where((s) => s.isNotEmpty)
        .toList();
  }
  if (original is Map) {
    final map = _decode(text);
    if (map is! Map) throw const FormatException('请按原有的对象格式编辑');
    return map;
  }
  if (field?.kind == KbFieldKind.boolean || original is bool) {
    return switch (text.toLowerCase()) {
      'true' || '是' || '1' => true,
      'false' || '否' || '0' => false,
      _ => throw const FormatException('布尔属性只能输入 true 或 false'),
    };
  }
  if (field?.kind == KbFieldKind.number || original is num) {
    final n = num.tryParse(text);
    if (n == null || !n.isFinite) throw const FormatException('请输入有效数字');
    return n;
  }
  if (original is String || field != null) return input;
  return _decode(text) ?? text;
}

Object? _decode(String text) {
  try {
    return jsonDecode(text);
  } on FormatException {
    return null;
  }
}
