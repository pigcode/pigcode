import 'dart:async';
import 'dart:convert';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../core/secure_store.dart';
import 'kb_local_store.dart';

typedef _Scope = (HostId, KbId);
_Scope _scope(KbSummary lib) => (lib.hostId, lib.id);

/// An unsubmitted capture is never part of the offline note upload queue.
@immutable
final class KbQuickDraft {
  const KbQuickDraft({
    required this.host,
    required this.kb,
    required this.token,
    required this.title,
    required this.body,
    required this.tasks,
    required this.anchor,
    required this.focus,
    required this.submitted,
    this.dueDate,
  });

  final HostId host;
  final KbId kb;
  final String token, title, body;
  final bool tasks, submitted;
  final String? dueDate;
  final int anchor, focus;

  factory KbQuickDraft.fromJson(Map<String, dynamic> j) => KbQuickDraft(
    host: j['host'] as String,
    kb: j['kb'] as String,
    token: j['token'] as String,
    title: j['title'] as String,
    body: j['body'] as String,
    tasks: j['tasks'] as bool,
    dueDate: j['dueDate'] as String?,
    anchor: j['anchor'] as int,
    focus: j['focus'] as int,
    submitted: j['submitted'] as bool,
  );

  Map<String, Object> toJson() => {
    'host': host,
    'kb': kb,
    'token': token,
    'title': title,
    'body': body,
    'tasks': tasks,
    'dueDate': ?dueDate,
    'anchor': anchor,
    'focus': focus,
    'submitted': submitted,
  };
}

/// One device-local encrypted file, atomically replaced. Only the random key
/// goes into the OS credential store. The file may hold long Markdown drafts.
final class KbPersonalStore extends ChangeNotifier {
  KbPersonalStore({
    required this._store,
    required this._credentials,
    required this._uuid,
  }) {
    ready = _load();
  }
  final KbLocalStore _store;
  final KeyValueSecureStore _credentials;
  final String Function() _uuid;
  final _cipher = AesGcm.with256bits();
  static const _keyName = 'kb_personal_key_v1';
  static final _aad = utf8.encode('pigcode/kb-local/v1');
  SecretKey? _key;
  final _reminders = <_Scope, String?>{};
  bool reminds(KbSummary lib, {String? day}) {
    final key = _scope(lib);
    return _reminders.containsKey(key) &&
        (day == null || _reminders[key] != day);
  }

  Future<bool> toggleReminder(KbSummary lib) async {
    if (!canWrite) return false;
    final key = _scope(lib);
    if (_reminders.containsKey(key)) {
      _reminders.remove(key);
    } else {
      _reminders[key] = null;
    }
    _schedule();
    return flush();
  }

  void dismissReminder(KbSummary lib, String day) {
    if (!reminds(lib)) return;
    _reminders[_scope(lib)] = day;
    _schedule();
  }

  final _searches = <KbSavedSearch>[];
  Iterable<KbSavedSearch> searches(KbSummary lib) =>
      _searches.reversed.where((s) => s.host == lib.hostId && s.kb == lib.id);
  bool pinned(KbSavedSearch search) => _searches.contains(search);
  Future<bool> toggleSearch(KbSavedSearch search) async {
    if (!canWrite || !search.meaningful) return false;
    if (!_searches.remove(search)) _searches.add(search);
    _schedule();
    return flush();
  }

  final _drafts = <_Scope, KbQuickDraft>{};
  final _recovered = <String>{};
  final _editing = <_Scope>{};
  late final Future<void> ready;
  bool _closed = false, _loaded = false, _unreadable = false, _autosave = true;
  int _revision = 0, _written = 0;
  bool _committedAutosave = true;
  String? _error;
  Future<void>? _pending;
  bool get loaded => _loaded;
  bool get canWrite => loaded && !_unreadable;
  bool get autosave => _autosave;
  bool get busy => _pending != null;
  bool get saved => canWrite && _error == null && _written == _revision;
  String? get error => _error;
  int get draftCount => _drafts.length;
  KbQuickDraft? draft(KbSummary lib) => _drafts[_scope(lib)];
  bool recovered(KbSummary lib) => _recovered.contains(draft(lib)?.token);
  bool beginEditing(KbSummary lib) => _editing.add(_scope(lib));
  bool editing(KbSummary lib) => _editing.contains(_scope(lib));
  void endEditing(KbSummary lib) => _editing.remove(_scope(lib));

  @override
  void dispose() {
    _closed = true;
    super.dispose();
  }

  void _changed() {
    if (!_closed) notifyListeners();
  }

  Future<void> _load() async {
    try {
      final data = await _store.readJsonString(kbPersonalStorageKey);
      if (data != null) {
        final encoded = await _credentials.read(_keyName);
        if (encoded == null) throw StateError('本机密钥不可用');
        final key = SecretKey(base64Decode(encoded));
        final payload = SecretBox.fromConcatenation(
          base64Decode(data),
          nonceLength: _cipher.nonceLength,
          macLength: 16,
        );
        final bytes = await _cipher.decrypt(payload, secretKey: key, aad: _aad);
        final document = jsonDecode(utf8.decode(bytes)) as Map<String, dynamic>;
        if (document['version'] != 1) throw const FormatException();
        final entries = (document['drafts'] as List)
            .cast<Map<String, dynamic>>()
            .map(KbQuickDraft.fromJson)
            .toList();
        for (final item
            in ((document['reminders'] as List?) ?? const <dynamic>[])
                .cast<Map<String, dynamic>>()) {
          _reminders[(item['host'] as String, item['kb'] as String)] =
              item['dismissed'] as String?;
        }
        _searches.addAll(
          ((document['searches'] as List?) ?? const <dynamic>[])
              .cast<Map<String, dynamic>>()
              .map(KbSavedSearch.fromJson),
        );
        _committedAutosave = _autosave = document['autosave'] as bool;
        for (final value in entries) {
          final scope = (value.host, value.kb);
          if (_drafts.containsKey(scope)) throw const FormatException();
          _drafts[scope] = value;
          _recovered.add(value.token);
        }
        _key = key;
      }
    } catch (_) {
      _drafts.clear();
      _searches.clear();
      _reminders.clear();
      _unreadable = true;
      _error = '无法读取本机记录，原文件已保留。请检查设备密钥后重新打开。';
    } finally {
      _loaded = true;
      _changed();
    }
  }

  Future<SecretKey> _ensureKey() async {
    if (_key != null) return _key!;
    final encoded = await _credentials.read(_keyName);
    if (encoded != null) return _key = SecretKey(base64Decode(encoded));
    final fresh = await _cipher.newSecretKey();
    final key = base64Encode(await fresh.extractBytes());
    await _credentials.write(_keyName, key);
    return _key = fresh;
  }

  /// Coalesce edits while the writer is in flight. No older snapshot can
  /// overwrite newer data or resurrect a discarded record.
  Future<void> _write() async {
    try {
      final key = await _ensureKey();
      while (_written != _revision) {
        final revision = _revision;
        final autosave = _autosave;
        final json = jsonEncode({
          'reminders': [
            for (final r in _reminders.entries)
              {'host': r.key.$1, 'kb': r.key.$2, 'dismissed': r.value},
          ],
          'version': 1,
          'autosave': _autosave,
          'searches': _searches.map((v) => v.toJson()).toList(),
          'drafts': _autosave
              ? _drafts.values.map((v) => v.toJson()).toList()
              : <Map<String, Object>>[],
        });
        final encrypted = await _cipher.encrypt(
          utf8.encode(json),
          secretKey: key,
          aad: _aad,
        );
        await _store.writeJsonString(
          kbPersonalStorageKey,
          base64Encode(encrypted.concatenation()),
        );
        _written = revision;
        _committedAutosave = autosave;
      }
    } catch (_) {
      _error = _autosave != _committedAutosave
          ? '自动保存设置未更改。请检查设备空间和访问权限后重试。'
          : '本机记录未保存，请检查设备空间和访问权限。';
      _autosave = _committedAutosave;
    } finally {
      _pending = null;
      _changed();
    }
  }

  void _schedule() {
    if (canWrite) {
      _revision++;
      _error = null;
      _pending ??= _write();
    }
    _changed();
  }

  Future<bool> flush() async {
    await ready;
    while (_pending != null) {
      await _pending;
    }
    return saved;
  }

  Future<bool> retry() {
    _schedule();
    return flush();
  }

  Future<bool> setAutosave(bool enabled) async {
    if (!canWrite) return false;
    _autosave = enabled;
    _schedule();
    return flush();
  }

  void edit(
    KbSummary lib, {
    required String title,
    required String body,
    required bool tasks,
    required int anchor,
    required int focus,
    bool submit = false,
    String? dueDate,
  }) {
    if (!_loaded) throw StateError('本机记录载入中');
    final scope = _scope(lib);
    final last = _drafts[scope];
    if (title.trim().isEmpty && body.trim().isEmpty) {
      if (_drafts.remove(scope) == null) return;
    } else {
      final changed =
          last == null ||
          title != last.title ||
          body != last.body ||
          tasks != last.tasks ||
          dueDate != last.dueDate;
      final submitted = submit || (!changed && last.submitted);
      if (!changed &&
          last.submitted == submitted &&
          last.anchor == anchor &&
          last.focus == focus) {
        return;
      }
      _drafts[scope] = KbQuickDraft(
        host: lib.hostId,
        kb: lib.id,
        token: changed ? _uuid() : last.token,
        title: title,
        body: body,
        tasks: tasks,
        dueDate: dueDate,
        anchor: anchor,
        focus: focus,
        submitted: submitted,
      );
    }
    if (_autosave) {
      _schedule();
    } else {
      _changed();
    }
  }

  Future<bool> forget(
    KbSummary lib,
    String token, {
    bool confirmed = false,
  }) async {
    final scope = _scope(lib);
    final last = _drafts[scope];
    if (last == null || last.token != token) return false;
    _drafts.remove(scope);
    if (!_autosave || !canWrite) {
      _changed();
      return true;
    }
    _schedule();
    if (await flush()) return true;
    if (!confirmed) {
      _drafts.putIfAbsent(scope, () => last);
      _changed();
    }
    return false;
  }
}

/// A pinned query stores the actual typed value, even if a schema label changes.
@immutable
final class KbSearchProperty {
  const KbSearchProperty({required this.condition, required this.caption});
  final KbFilterExprCondition condition;
  final String caption;

  bool matches(Map<String, Object?> fields) {
    final actual = fields[condition.field];
    if (condition.cmp == KbFilterOp.contains && actual is List) {
      return actual.contains(condition.value);
    }
    return actual == condition.value;
  }

  factory KbSearchProperty.fromJson(Map<String, dynamic> raw) =>
      KbSearchProperty(
        caption: raw['caption'] as String,
        condition: KbFilterExprCondition.fromJson(
          raw['condition'] as Map<String, dynamic>,
        ),
      );
  Map<String, Object> toJson() => {
    'condition': condition.toJson(),
    'caption': caption,
  };
  @override
  bool operator ==(Object other) =>
      other is KbSearchProperty && other.condition == condition;
  @override
  int get hashCode => condition.hashCode;
}

@immutable
final class KbSavedSearch {
  const KbSavedSearch({
    required this.host,
    required this.kb,
    required this.text,
    this.tasks = false,
    this.property,
    this.related = false,
    this.checked,
    this.tag,
    this.folder,
    this.type,
    this.due,
  });
  final HostId host;
  final KbId kb;
  final String text;
  final bool tasks;
  final KbSearchProperty? property;
  final bool related;
  final bool? checked;
  final String? tag, folder, type, due;
  bool get meaningful =>
      text.isNotEmpty ||
      tag != null ||
      folder != null ||
      type != null ||
      property != null ||
      (tasks && (checked != false || due != null));
  String get label => [
    if (tasks)
      due == 'today'
          ? '今天'
          : due == 'overdue'
          ? '逾期'
          : checked == null
          ? '全部待办'
          : checked!
          ? '已完成'
          : '未完成',
    if (text.isNotEmpty) text,
    if (tag != null) '#$tag',
    if (folder != null) '$folder/',
    ?type,
    ?property?.caption,
    if (related) '包含相关笔记',
  ].join(' · ');

  factory KbSavedSearch.fromJson(Map<String, dynamic> j) => KbSavedSearch(
    host: j['host'] as String,
    kb: j['kb'] as String,
    text: j['text'] as String,
    tasks: j['tasks'] as bool,
    checked: j['checked'] as bool?,
    tag: j['tag'] as String?,
    folder: j['folder'] as String?,
    type: j['type'] as String?,
    property: j['property'] == null
        ? null
        : KbSearchProperty.fromJson(j['property'] as Map<String, dynamic>),
    related: j['related'] == true,
    due: j['due'] as String?,
  );
  Map<String, Object?> toJson() => {
    'host': host,
    'kb': kb,
    'text': text,
    'tasks': tasks,
    'checked': checked,
    'tag': tag,
    'folder': folder,
    'type': type,
    if (property != null) 'property': property!.toJson(),
    if (related) 'related': true,
    'due': due,
  };
  (
    String,
    String,
    String,
    bool,
    bool?,
    String?,
    String?,
    String?,
    String?,
    KbSearchProperty?,
    bool,
  )
  get _fields => (
    host,
    kb,
    text,
    tasks,
    checked,
    tag,
    folder,
    type,
    due,
    property,
    related,
  );
  @override
  bool operator ==(Object other) =>
      other is KbSavedSearch && other._fields == _fields;
  @override
  int get hashCode => _fields.hashCode;
}
