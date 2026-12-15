import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/kb.dart';

void main() {
  test('大草稿后台写入后按主机还原，失败时保留最后成功的版本', () async {
    final tmp = await Directory.systemTemp.createTemp('pigcode_kb_long_draft_');
    addTearDown(() => tmp.delete(recursive: true));
    KbOfflineCache fresh() =>
        KbOfflineCache(store: FileSystemKbLocalStore(baseDirectory: tmp));
    final cache = fresh();
    final body = '合作记录 🌿 中文正文和空格  \n' * 10000;
    final original = KbPendingDraft(
      hostId: 'a',
      kbId: 'kb',
      relPath: '发布.md',
      rawContent: body,
      baseRevision: 3,
      queuedAtIso: '2026-12-15',
      properties: const {
        'tags': ['离线', '归档'],
      },
    );
    await Future.wait([
      cache.forHost('a').enqueueDraft(original),
      cache
          .forHost('b')
          .enqueueDraft(
            const KbPendingDraft(
              hostId: 'b',
              kbId: 'kb',
              relPath: '发布.md',
              rawContent: '另一台主机',
              baseRevision: 3,
              queuedAtIso: '2026-12-15',
            ),
          ),
    ]);
    final disk = Directory(
      '${tmp.path}/meta/$kbPendingDraftsStorageKey.json.tmp',
    );
    await disk.create();
    await expectLater(
      cache.forHost('a').enqueueDraft(original.copyWith(rawContent: '$body追加')),
      throwsA(isA<FileSystemException>()),
    );
    expect(
      cache.forHost('a').getDraft('kb', '发布.md')?.rawContent == body,
      isTrue,
    );
    final restored = fresh();
    await restored.hydrate();
    expect(
      restored.forHost('a').getDraft('kb', '发布.md')?.rawContent == body,
      isTrue,
    );
    expect(
      restored.forHost('a').getDraft('kb', '发布.md')?.properties,
      original.properties,
    );
    expect(restored.forHost('b').getDraft('kb', '发布.md')?.rawContent, '另一台主机');
    await disk.delete();
    await cache
        .forHost('a')
        .enqueueDraft(original.copyWith(rawContent: '$body追加'));
    final retry = fresh();
    await retry.hydrate();
    expect(
      retry.forHost('a').getDraft('kb', '发布.md')?.rawContent == '$body追加',
      isTrue,
    );
  });
}
