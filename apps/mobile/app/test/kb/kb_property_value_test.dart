import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb/kb_property_value.dart';

void main() {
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
