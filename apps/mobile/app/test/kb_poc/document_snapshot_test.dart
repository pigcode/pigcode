import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';

void main() {
  test('长文快照不会被后续输入、跨块修改、撤销和元数据更新污染', () {
    final lines = List.generate(10000, (i) => '段落 $i 记录 📝');
    final original = lines.join('\n');
    final doc = DocumentBuffer.fromMarkdown(original);
    final first = doc.snapshot();
    expect(identical(first, doc.snapshot()), isTrue);
    final middle = doc.blockAt(4852);
    doc.replaceBlockText(middle.id, 0, 2, '编辑');
    final typed = doc.snapshot();
    final edited = original.replaceFirst('段落 4852', '编辑 4852');
    doc.splitBlockAt(DocPos(blockId: middle.id, utf16Offset: 2));
    final split = doc.snapshot();
    expect(doc.undo(), isTrue);
    final afterUndo = doc.snapshot();
    expect(doc.redo(), isTrue);
    expect(
      doc.toMarkdown() == edited.replaceFirst('编辑 4852', '编辑\n 4852'),
      isTrue,
    );
    expect(
      doc.tryUpdateFrontmatter('---\nowner: QA\n---\n${doc.toMarkdown()}'),
      isTrue,
    );
    expect(doc.toMarkdown().startsWith('---\nowner: QA\n---\n段落 0'), isTrue);
    expect(split.text == edited.replaceFirst('编辑 4852', '编辑\n 4852'), isTrue);
    expect(typed.text == edited, isTrue);
    expect(afterUndo.text == edited, isTrue);
    expect(first.text == original, isTrue);
    // Exercise both sides of several chunk boundaries, including the final row.
    final ids = [0, 127, 128, 255, 256, 2047, 2048, doc.blockCount - 1];
    for (final index in ids) {
      final node = doc.blockAt(index);
      final prior = doc.snapshot();
      doc.replaceBlockText(node.id, 0, 0, '前缀');
      final body = doc.blocks.map((e) => e.source).join('\n');
      expect(doc.toMarkdown() == '---\nowner: QA\n---\n$body', isTrue);
      expect(doc.toMarkdown() != prior.text, isTrue);
    }
  });
}
