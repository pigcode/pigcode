part of 'kb_data_view.dart';

/// Cursors are bound to one view, filter, library and live connection.
/// Only the tapped/scrolled column changes. Failures leave existing rows usable.
class _BoardWindow {
  _BoardWindow(this.client, this.kbId, this.view, this.text);
  final KbRpcClient client;
  final KbId kbId;
  final KbDataView view;
  final String text;
  final _groups = <String?, KbBoardColumn>{};
  final busy = <String?>{}, failed = <String?>{}, expired = <String?>{};
  final _seen = <String>{};
  int total = 0, sourceCount = 0;

  KbViewQueryResult get result => KbViewQueryResult(
    view: view,
    columns: view.columns,
    totalCount: total,
    groups: [for (final col in _groups.values) col.group],
  );
  int? count(String? key) => _groups[key]?.group.totalCount;
  bool hasNext(String? key) => _groups[key]?.nextCursor != null;

  Future<KbBoardPage> _request([String? cursor]) => client.boardPage(
    KbBoardPageParams(
      kbId: kbId,
      view: view,
      text: text,
      limit: cursor == null ? 36 : 200,
      cursor: cursor,
    ),
  );

  Future<void> first() async {
    final page = await _request();
    if (page.kbId != kbId || page.sourceCount < page.totalCount) {
      throw StateError('看板范围已变化。');
    }
    sourceCount = page.sourceCount;
    total = page.totalCount;
    int sum = 0;
    for (final col in page.columns) {
      final g = col.group;
      if (_groups.containsKey(g.key) ||
          g.totalCount < g.rows.length ||
          (g.totalCount > g.rows.length) != (col.nextCursor != null) ||
          g.rows.any((r) => !_seen.add(r.note.noteKey))) {
        throw StateError('看板分组不完整。');
      }
      sum += g.totalCount;
      _groups[g.key] = col;
    }
    if (sum != total) throw StateError('看板总数不一致。');
  }

  Future<void> more(String? key) async {
    final previous = _groups[key];
    final cursor = previous?.nextCursor;
    if (previous == null || cursor == null || !busy.add(key)) return;
    failed.remove(key);
    try {
      final page = await _request(cursor);
      if (page.kbId != kbId ||
          page.totalCount != total ||
          page.sourceCount != sourceCount ||
          page.columns.length != 1) {
        throw StateError('请刷新看板。');
      }
      final next = page.columns.single;
      final g = next.group;
      final size = previous.group.rows.length + g.rows.length;
      final keys = g.rows.map((r) => r.note.noteKey).toSet();
      if (g.key != key ||
          g.totalCount != previous.group.totalCount ||
          g.rows.isEmpty ||
          size > g.totalCount ||
          (size < g.totalCount) != (next.nextCursor != null) ||
          next.nextCursor == cursor ||
          keys.length != g.rows.length ||
          keys.any(_seen.contains)) {
        throw StateError('看板内容已变化。');
      }
      _seen.addAll(keys);
      _groups[key] = KbBoardColumn(
        group: KbViewGroup(
          key: key,
          label: g.label,
          totalCount: g.totalCount,
          rows: [...previous.group.rows, ...g.rows],
        ),
        nextCursor: next.nextCursor,
      );
    } on RpcRemoteException catch (e) {
      if (e.code == ErrorCode.conflict) {
        expired.add(key);
      } else {
        failed.add(key);
      }
    } on StateError {
      expired.add(key);
    } catch (_) {
      failed.add(key);
    } finally {
      busy.remove(key);
    }
  }
}
