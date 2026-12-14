import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb/kb_data_view.dart';
import 'package:pigcode_mobile/features/kb/kb_property_value.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

void main() {
  test('renaming a note type retains hidden metadata and option labels', () {
    const type = KbNoteType(
      slug: 'task',
      name: '任务',
      schemaVersion: 1,
      defaultTemplate: 'task',
      defaultFolder: '任务',
      fields: [
        KbFieldDef(
          key: 'status',
          kind: KbFieldKind.select,
          label: '进度',
          required: true,
          defaultValue: 'todo',
          options: [KbSelectOption(value: 'todo', label: '待办', color: 'amber')],
        ),
        KbFieldDef(
          key: 'rel',
          kind: KbFieldKind.relation,
          label: '关联',
          multiple: true,
          targetTypes: ['task'],
        ),
      ],
    );
    final updated = kbEditedNoteType(
      initial: type,
      slug: type.slug,
      name: '团队任务',
      fieldKey: 'status',
      fieldKind: KbFieldKind.select,
      optionsText: 'todo',
    );
    expect(updated.name, '团队任务');
    expect(updated.fields, type.fields);
    expect(updated.defaultTemplate, 'task');
    expect(updated.defaultFolder, '任务');
  });
  test('field editors retain strings, lists and structured fields', () {
    for (final original in <Object>[
      '001',
      'false',
      0,
      false,
      ['a,b', 'c'],
      [1, 2],
      {'url': 'a#b'},
    ]) {
      expect(
        kbPropertyFromText('key', kbPropertyText(original), original: original),
        original,
      );
    }
    expect(kbPropertyFromText('owner', '001', original: 'old'), '001');
    expect(kbPropertyFromText('aliases', '001， 模板, A'), ['001', '模板', 'A']);
    expect(kbPropertyFromText('tags', '["a,b","c"]'), ['a,b', 'c']);
    expect(kbPropertyFromText('n', '9', original: 1), 9);
    expect(
      () => kbPropertyFromText('n', 'not a number', original: 0),
      throwsFormatException,
    );
    expect(() => kbPropertyFromText('tags', '[a]'), throwsFormatException);
  });
}
