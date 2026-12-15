import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb_poc/delta_input_bridge.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/features/kb_poc/editor_controller.dart';
import 'package:pigcode_mobile/features/kb_poc/projection.dart';

void main() {
  test('源码行号包含属性、空行、表格与代码块，多次跨页编辑和撤销保持一致', () {
    const header = '---\nowner: 安娜\n---\n';
    final original =
        '$header${List.generate(1024, (n) => n % 60 == 0
            ? '~~~dart\n// 第 $n 行\n~~~'
            : n % 91 == 0
            ? '| 字段 | 名称 |\n| --- | --- |\n| a | b |'
            : '正文 $n 📝').join('\n')}\n';
    final doc = DocumentBuffer.fromMarkdown(original);
    void verify() {
      final lines = doc.toMarkdown().split('\n');
      expect(doc.firstBodyLine, 4);
      expect(doc.lineCount, lines.length);
      expect(doc.startOfLine(0), isNull);
      expect(doc.startOfLine(3), isNull);
      expect(doc.startOfLine(lines.length + 1), isNull);
      final seen = <int>{};
      var line = 4;
      for (var i = 0; i < doc.blockCount; i++) {
        final block = doc.blockAt(i);
        if (!seen.add(block.id) ||
            doc.indexOfBlock(block.id) != i ||
            doc.blockById(block.id) != block) {
          fail('段落编号重复或失效 $i');
        }
        var offset = 0;
        for (final part in block.source.split('\n')) {
          final pos = DocPos(blockId: block.id, utf16Offset: offset);
          if (doc.startOfLine(line) != pos ||
              doc.lineOf(pos) != line ||
              part != lines[line - 1]) {
            fail('第 $line 行定位异常');
          }
          offset += part.length + 1;
          line++;
        }
      }
      expect(line, lines.length + 1);
    }

    verify();
    final before = doc.snapshot();
    for (final point in [127, 256, 512, 1, 640, 128, 900, 255]) {
      final block = doc.blockAt(point);
      doc.splitBlockAt(DocPos(blockId: block.id, utf16Offset: 1));
      verify();
      doc.replaceBlockText(doc.blockAt(point + 1).id, 0, 0, '首行\n第二行\n尾行');
      verify();
      doc.mergeWithPrevious(doc.blockAt(point + 2).id);
      verify();
    }
    final last = doc.snapshot();
    doc.setSelection(
      DocSelection(
        anchor: DocPos(blockId: doc.blockAt(960).id, utf16Offset: 1),
        focus: DocPos(blockId: doc.blockAt(57).id, utf16Offset: 0),
      ),
    );
    doc.replaceSelection('## 选区替换\n段落\n');
    verify();
    doc.undo();
    verify();
    expect(doc.toMarkdown(), last.text);
    while (doc.undo()) {
      verify();
    }
    expect(doc.toMarkdown(), original);
    expect(before.text, original);
    while (doc.redo()) {
      verify();
    }
    expect(before.text, original);
  });

  test('跨段粘贴到正文的 YAML 示例应原样保留', () {
    final doc = DocumentBuffer.fromMarkdown('序言\n第一段\n第二段\n尾声');
    doc.setSelection(
      DocSelection(
        anchor: DocPos(blockId: doc.blockAt(1).id, utf16Offset: 0),
        focus: DocPos(blockId: doc.blockAt(2).id, utf16Offset: 3),
      ),
    );
    const sample = '---\nowner: 小许\n---\n## 下一节\n一段文字';
    doc.replaceSelection(sample);
    expect(doc.toMarkdown(), '序言\n$sample\n尾声');
    expect(doc.frontmatter, isNull);
    expect(doc.undo(), isTrue);
    expect(doc.toMarkdown(), '序言\n第一段\n第二段\n尾声');
    expect(doc.redo(), isTrue);
    expect(doc.toMarkdown(), '序言\n$sample\n尾声');
  });

  test('同段粘贴多行应立即解析新标题、待办和代码，保留两边内容', () {
    final doc = DocumentBuffer.fromMarkdown('开头结尾\n下一段');
    final first = doc.blockAt(0).id;
    final last = doc.blockAt(1).id;
    doc.setSelection(
      DocSelection.collapsed(DocPos(blockId: first, utf16Offset: 2)),
    );
    const paste = '填充\n## 复核\n- [ ] 核对清单\n~~~dart\n// 正文\n~~~\n继续';
    const expected = '开头$paste结尾\n下一段';
    doc.replaceSelection(paste);
    expect(doc.toMarkdown(), expected);
    expect(doc.blocks.map((b) => b.kind), [
      BlockKind.paragraph,
      BlockKind.heading,
      BlockKind.listItem,
      BlockKind.codeFence,
      BlockKind.paragraph,
      BlockKind.paragraph,
    ]);
    expect(doc.blockAt(2).isTaskItem, isTrue);
    expect(doc.selection.focus.blockId, doc.blockAt(4).id);
    expect(doc.selection.focus.utf16Offset, 2);
    expect(doc.blockAt(0).id, first);
    expect(doc.indexOfBlock(last), 5);
    expect(doc.undoDepth, 1);
    doc.undo();
    expect(doc.toMarkdown(), '开头结尾\n下一段');
    doc.redo();
    expect(doc.toMarkdown(), expected);
  });

  testWidgets('粘贴跨行后输入法仅持有新段，续写不会重复整段，撤销两次回到原文', (tester) async {
    final editor = KbEditorController.fromMarkdown('原文');
    final doc = editor.document;
    final changes = <String>[];
    editor.onDocumentEdited = (body) => changes.add(body.text);
    editor.setCaret(doc.blockAt(0).id, 1);
    final bridge = KbDeltaInputBridge(controller: editor);
    editor.onSyncPlatformInput = bridge.openOrSyncConnection;
    bridge.openOrSyncConnection();
    addTearDown(() {
      bridge.closeConnection();
      editor.dispose();
    });
    void insert(String text) {
      final window = bridge.currentTextEditingValue!;
      final offset = window.selection.extentOffset;
      bridge.updateEditingValueWithDeltas([
        TextEditingDeltaInsertion(
          oldText: window.text,
          textInserted: text,
          insertionOffset: offset,
          selection: TextSelection.collapsed(offset: offset + text.length),
          composing: TextRange.empty,
        ),
      ]);
    }

    insert('始\n## 示例\n后');
    expect(doc.blockCount, 3);
    expect(bridge.currentTextEditingValue!.text, endsWith('后文'));
    expect(bridge.currentTextEditingValue!.text, isNot(contains('示例')));
    insert('续');
    expect(doc.toMarkdown(), '原始\n## 示例\n后续文');
    expect(changes, ['原始\n## 示例\n后文', '原始\n## 示例\n后续文']);
    expect(bridge.connectionOpenCount, 1);
    editor.undo();
    editor.undo();
    expect(doc.toMarkdown(), '原文');
  });
  testWidgets('多行粘贴与选区同步同批到达时，只发布一次并切换到最后一段', (tester) async {
    final editor = KbEditorController.fromMarkdown('原文');
    final doc = editor.document;
    final changes = <String>[];
    editor.onDocumentEdited = (body) => changes.add(body.text);
    editor.setCaret(doc.blockAt(0).id, 1);
    final bridge = KbDeltaInputBridge(controller: editor);
    editor.onSyncPlatformInput = bridge.openOrSyncConnection;
    bridge.openOrSyncConnection();
    addTearDown(() {
      bridge.closeConnection();
      editor.dispose();
    });
    const selection = TextSelection.collapsed(offset: 5);
    bridge.updateEditingValueWithDeltas([
      const TextEditingDeltaInsertion(
        oldText: '原文',
        textInserted: '始\n末尾',
        insertionOffset: 1,
        selection: selection,
        composing: TextRange.empty,
      ),
      const TextEditingDeltaNonTextUpdate(
        oldText: '原始\n末尾文',
        selection: selection,
        composing: TextRange.empty,
      ),
    ]);
    expect(doc.toMarkdown(), '原始\n末尾文');
    expect(changes, ['原始\n末尾文']);
    expect(
      bridge.currentTextEditingValue!.text,
      equals('$kLeadingSentinel末尾文'),
    );
    expect(bridge.currentTextEditingValue!.selection.extentOffset, 3);
    expect(doc.undoDepth, 1);
  });

  testWidgets('整窗更新跨行时输入法可继续编辑，跨段全选后仅替换选区一次', (tester) async {
    final editor = KbEditorController.fromMarkdown('原文');
    final doc = editor.document;
    final bridge = KbDeltaInputBridge(controller: editor);
    editor.onSyncPlatformInput = bridge.openOrSyncConnection;
    bridge.openOrSyncConnection();
    addTearDown(() {
      bridge.closeConnection();
      editor.dispose();
    });
    void update(String value, int pos) => bridge.updateEditingValue(
      TextEditingValue(
        text: value,
        selection: TextSelection.collapsed(offset: pos),
      ),
    );
    update('原始\n尾文', 4);
    expect(doc.toMarkdown(), '原始\n尾文');
    expect(bridge.currentTextEditingValue!.text, '$kLeadingSentinel尾文');
    update('$kLeadingSentinel尾声文', 3);
    expect(doc.toMarkdown(), '原始\n尾声文');
    expect(bridge.currentTextEditingValue!.text, '$kLeadingSentinel尾声文');
    editor.setSelection(
      DocSelection(
        anchor: DocPos(blockId: doc.blockAt(0).id, utf16Offset: 1),
        focus: DocPos(blockId: doc.blockAt(1).id, utf16Offset: 2),
      ),
    );
    expect(bridge.isMultiBlockWindow, isTrue);
    update('始\n最后一段', 6);
    expect(doc.toMarkdown(), '原始\n最后一段文');
    expect(bridge.currentTextEditingValue!.text, '$kLeadingSentinel最后一段文');
    editor.undo();
    expect(doc.toMarkdown(), '原始\n尾声文');
  });

  test('仅含属性且结尾无换行的笔记首次写入、更新属性再撤销要无损', () {
    const source = '---\nowner: 林\n---';
    final doc = DocumentBuffer.fromMarkdown(source);
    expect(doc.lineCount, 3);
    doc.replaceSelection('第一行');
    expect(doc.toMarkdown(), '$source\n第一行');
    expect(doc.lineCount, 4);
    expect(doc.tryUpdateFrontmatter('---\nowner: 许\n---\n第一行'), isTrue);
    expect(doc.toMarkdown(), '---\nowner: 许\n---\n第一行');
    doc.undo();
    expect(doc.toMarkdown(), '---\nowner: 许\n---\n');
  });

  test('富文本末尾输入和退格与全量渲染一致，触碰语法或链接走完整投影', () {
    const raw = '发布 **粗体** 和 [[操作记录|说明]] 以及 ==高亮== 备注';
    final editor = KbEditorController.fromMarkdown(raw);
    addTearDown(editor.dispose);
    final doc = editor.document;
    final id = doc.blockAt(0).id;
    editor.setCaret(id, raw.length);
    DisplayProjection build() {
      final b = doc.blockAt(0);
      return buildDisplayProjection(
        block: b,
        projection: editor.projectionForBlock(b),
        colors: PigcodeColors.light,
      );
    }

    var displayed = build();
    var before = raw;
    for (final suffix in [
      '备注🌿',
      '备注🌿 今天',
      '备注🌿 今天 test',
      '备注🌿',
      '另一条',
      '备注',
      '**再加粗**',
      '[[另一个链接]]',
    ]) {
      final after = raw.replaceFirst('备注', suffix);
      doc.replaceBlockText(id, raw.length - 2, before.length, suffix);
      final full = build();
      final updated = displayed.editPlainTail(before, after, full.projection);
      if (suffix.startsWith('**') || suffix.startsWith('[[')) {
        expect(updated, isNull);
      } else {
        expect(updated, isNotNull, reason: after);
        expect(updated!.displayText, full.displayText);
        expect(updated.textSpan, full.textSpan);
        for (var i = 0; i <= after.length; i++) {
          expect(
            updated.offsetMap.sourceToDisplay(i),
            full.offsetMap.sourceToDisplay(i),
          );
        }
        for (var i = 0; i <= full.displayText.length; i++) {
          expect(
            updated.offsetMap.displayToSource(i),
            full.offsetMap.displayToSource(i),
          );
        }
      }
      displayed = updated ?? full;
      before = after;
    }
  });
}
