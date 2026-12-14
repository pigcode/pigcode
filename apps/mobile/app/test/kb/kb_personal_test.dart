import 'dart:async';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/kb.dart';

import '../helpers/fake_rpc_transport.dart';
import 'kb_fake_host.dart';

class _BusyDisk implements KbLocalStore {
  final started = Completer<void>();
  final release = Completer<void>();
  int writes = 0;
  bool fail = false;
  String? data;
  @override
  Future<String?> readJsonString(String key) async => data;
  @override
  Future<void> writeJsonString(String key, String value) async {
    if (++writes == 1) {
      started.complete();
      await release.future;
    }
    if (fail) throw const FileSystemException('no space');
    data = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  final a = FakeKbHostServer(hostId: 'a').kbs.first;
  final b = FakeKbHostServer(hostId: 'b').kbs.first;
  final c = FakeKbHostServer(hostId: 'a').kbs.last;
  var seq = 0;
  Future<KbPersonalStore> open(
    KbLocalStore store,
    InMemorySecureStore keys,
  ) async {
    final book = KbPersonalStore(
      store: store,
      credentials: keys,
      uuid: () => 'id-${seq++}',
    );
    await book.ready;
    addTearDown(book.dispose);
    return book;
  }

  test('旧临时目录迁移后可以重启读取，不能用旧副本覆盖当前草稿', () async {
    final root = await Directory.systemTemp.createTemp('kb-migrate');
    addTearDown(() => root.delete(recursive: true));
    final old = Directory('${root.path}/legacy');
    final target = Directory('${root.path}/support');
    await FileSystemKbLocalStore(
      baseDirectory: old,
    ).writeJsonString(kbPendingDraftsStorageKey, '旧记录');
    final moved = FileSystemKbLocalStore(
      baseDirectory: target,
      legacyDirectory: old,
    );
    expect(await moved.readJsonString(kbPendingDraftsStorageKey), '旧记录');
    expect(await old.exists(), isFalse);
    await moved.writeJsonString(kbPendingDraftsStorageKey, '更新后的内容');
    await FileSystemKbLocalStore(
      baseDirectory: old,
    ).writeJsonString(kbPendingDraftsStorageKey, '较旧版本');
    await FileSystemKbLocalStore(
      baseDirectory: old,
    ).writeJsonString(kbPersonalStorageKey, 'sealed');
    final restarted = FileSystemKbLocalStore(
      baseDirectory: target,
      legacyDirectory: old,
    );
    expect(await restarted.readJsonString(kbPendingDraftsStorageKey), '更新后的内容');
    expect(await restarted.readJsonString(kbPersonalStorageKey), 'sealed');
    expect(
      await FileSystemKbLocalStore(
        baseDirectory: old,
      ).readJsonString(kbPendingDraftsStorageKey),
      '较旧版本',
    );
  });
  test('加密草稿写入应用支持目录，按主机和知识库隔离，长文与光标可以恢复', () async {
    final dir = await Directory.systemTemp.createTemp('kbquick');
    addTearDown(() => dir.delete(recursive: true));
    final disk = FileSystemKbLocalStore(baseDirectory: dir);
    final key = InMemorySecureStore();
    final first = await open(disk, key);
    first.edit(
      a,
      title: '未提交',
      body: '回顾 📝\n' * 5000,
      tasks: false,
      anchor: 5,
      focus: 9,
    );
    first.edit(b, title: '新主机', body: '第二份', tasks: true, anchor: 1, focus: 2);
    expect(await first.flush(), isTrue);
    expect(
      (await disk.readJsonString(kbPersonalStorageKey))!,
      isNot(contains('未提交')),
    );
    expect(key.data.values.single.length, lessThan(100));
    final next = await open(disk, key);
    expect(next.draft(c), isNull);
    expect(next.draft(a)!.body, '回顾 📝\n' * 5000);
    expect(next.draft(b)!.tasks, isTrue);
    expect(next.draft(a)!.focus, 9);
    expect(next.draft(a)!.anchor, 5);
    expect(next.recovered(a), isTrue);
    expect(await next.forget(a, next.draft(a)!.token), isTrue);
    final last = await open(disk, key);
    expect(last.draft(a), isNull);
    expect(last.draft(b)!.title, '新主机');
    expect(await last.setAutosave(false), isTrue);
    expect(last.draft(b), isNotNull);
    final after = await open(disk, key);
    expect(after.autosave, isFalse);
    expect(after.draft(b), isNull);
  });
  test('写入中继续编辑只保留最终版本，丢弃失败时可重试，旧版本回执不会清空新草稿', () async {
    final disk = _BusyDisk();
    final key = InMemorySecureStore();
    final book = await open(disk, key);
    void type(String text) =>
        book.edit(a, title: '', body: text, tasks: false, anchor: 0, focus: 0);
    type('第一版');
    await disk.started.future;
    final old = book.draft(a)!.token;
    for (var i = 0; i < 150; i++) {
      type('新内容 $i');
    }
    expect(await book.forget(a, old, confirmed: true), isFalse);
    expect(book.saved, isFalse);
    disk.release.complete();
    expect(await book.flush(), isTrue);
    expect(disk.writes, 2);
    final next = await open(disk, key);
    expect(next.draft(a)!.body, '新内容 149');
    disk.fail = true;
    expect(await next.forget(a, next.draft(a)!.token), isFalse);
    expect(next.error, isNotNull);
    expect(next.draft(a)!.body, '新内容 149');
    disk.fail = false;
    expect(await next.retry(), isTrue);
    expect(await next.forget(a, next.draft(a)!.token), isTrue);
    expect((await open(disk, key)).draft(a), isNull);
  });
  test('存储失败不能假装已经关闭自动保存或移除本机副本', () async {
    final disk = _BusyDisk();
    disk.release.complete();
    final key = InMemorySecureStore();
    final book = await open(disk, key);
    book.edit(a, title: '', body: '保留原始草稿', tasks: false, anchor: 0, focus: 0);
    expect(await book.flush(), isTrue);
    disk.fail = true;
    expect(await book.setAutosave(false), isFalse);
    expect(book.autosave, isTrue);
    expect(book.error, contains('自动保存设置未更改'));
    expect(book.draft(a)!.body, '保留原始草稿');
    disk.fail = false;
    expect(await book.retry(), isTrue);
    expect((await open(disk, key)).draft(a)!.body, '保留原始草稿');
  });

  test('重装或密钥不可用时不覆盖旧草稿', () async {
    final disk = InMemoryKbLocalStore();
    final keys = InMemorySecureStore();
    final book = await open(disk, keys);
    book.edit(a, title: '', body: '原有内容', tasks: false, anchor: 0, focus: 0);
    expect(await book.flush(), isTrue);
    final before = await disk.readJsonString(kbPersonalStorageKey);
    final locked = await open(disk, InMemorySecureStore());
    expect(locked.error, isNotNull);
    locked.edit(a, title: '', body: '另一份', tasks: false, anchor: 0, focus: 0);
    expect(await locked.flush(), isFalse);
    expect(await disk.readJsonString(kbPersonalStorageKey), before);
    expect((await open(disk, keys)).draft(a)!.body, '原有内容');
  });
}
