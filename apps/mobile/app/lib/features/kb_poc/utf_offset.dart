import 'dart:typed_data';

/// Pure-Dart UTF-8 byte offset <-> UTF-16 code unit offset mapper.
///
/// Rust `pigcode-kb` and shared golden fixtures (`fixtures/kb_live_preview/*.json`)
/// specify offsets in UTF-8 bytes, whereas Dart `String` indexes UTF-16 code units.
/// This converter handles ASCII (1B -> 1u), 2-byte UTF-8 (2B -> 1u), CJK/BMP
/// (3B -> 1u), and supplementary characters / Emoji surrogate pairs (4B -> 2u)
/// without ever splitting a multi-byte character or UTF-16 surrogate pair.
abstract final class UtfOffsetConverter {
  /// Returns the exact UTF-8 byte length of [text].
  static int utf8ByteLength(String text) {
    var bytes = 0;
    final len = text.length;
    for (var i = 0; i < len; i++) {
      final cu = text.codeUnitAt(i);
      if (cu <= 0x7F) {
        bytes += 1;
      } else if (cu <= 0x7FF) {
        bytes += 2;
      } else if (cu >= 0xD800 &&
          cu <= 0xDBFF &&
          i + 1 < len &&
          _isLowSurrogate(text.codeUnitAt(i + 1))) {
        bytes += 4;
        i += 1;
      } else {
        bytes += 3;
      }
    }
    return bytes;
  }

  /// Converts a UTF-8 byte offset in [text] into a safe UTF-16 code unit offset.
  ///
  /// Out-of-bounds offsets are clamped to `[0, text.length]`. Offsets landing
  /// mid-character snap to the start of that character so surrogate pairs are
  /// never split.
  static int utf8ToUtf16(String text, int utf8Offset) {
    if (utf8Offset <= 0) {
      return 0;
    }
    var bytes = 0;
    final len = text.length;
    for (var i = 0; i < len; i++) {
      if (bytes == utf8Offset) {
        return i;
      }
      final cu = text.codeUnitAt(i);
      final int charBytes;
      final int charUnits;
      if (cu <= 0x7F) {
        charBytes = 1;
        charUnits = 1;
      } else if (cu <= 0x7FF) {
        charBytes = 2;
        charUnits = 1;
      } else if (cu >= 0xD800 &&
          cu <= 0xDBFF &&
          i + 1 < len &&
          _isLowSurrogate(text.codeUnitAt(i + 1))) {
        charBytes = 4;
        charUnits = 2;
      } else {
        charBytes = 3;
        charUnits = 1;
      }
      if (bytes + charBytes > utf8Offset) {
        return i;
      }
      bytes += charBytes;
      if (charUnits == 2) {
        i += 1;
      }
    }
    return len;
  }

  /// Converts a UTF-16 code unit offset in [text] into a UTF-8 byte offset.
  ///
  /// If [utf16Offset] falls on a low surrogate following a high surrogate, it
  /// snaps to the start of the surrogate pair before computing bytes.
  static int utf16ToUtf8(String text, int utf16Offset) {
    final clamped = clampUtf16Boundary(text, utf16Offset);
    var bytes = 0;
    for (var i = 0; i < clamped; i++) {
      final cu = text.codeUnitAt(i);
      if (cu <= 0x7F) {
        bytes += 1;
      } else if (cu <= 0x7FF) {
        bytes += 2;
      } else if (cu >= 0xD800 &&
          cu <= 0xDBFF &&
          i + 1 < clamped &&
          _isLowSurrogate(text.codeUnitAt(i + 1))) {
        bytes += 4;
        i += 1;
      } else {
        bytes += 3;
      }
    }
    return bytes;
  }

  /// Clamps [utf16Offset] to `[0, text.length]` and ensures it never splits a
  /// UTF-16 surrogate pair (snapping backward to the high surrogate if needed).
  static int clampUtf16Boundary(String text, int utf16Offset) {
    if (utf16Offset <= 0) {
      return 0;
    }
    if (utf16Offset >= text.length) {
      return text.length;
    }
    if (_isLowSurrogate(text.codeUnitAt(utf16Offset)) &&
        _isHighSurrogate(text.codeUnitAt(utf16Offset - 1))) {
      return utf16Offset - 1;
    }
    return utf16Offset;
  }

  /// Steps one Unicode scalar backward from [utf16Offset], respecting
  /// surrogate pairs (e.g. Emoji deletes both code units in a single Backspace).
  static int prevCodePointOffset(String text, int utf16Offset) {
    final cur = clampUtf16Boundary(text, utf16Offset);
    if (cur <= 0) {
      return 0;
    }
    if (cur >= 2 &&
        _isLowSurrogate(text.codeUnitAt(cur - 1)) &&
        _isHighSurrogate(text.codeUnitAt(cur - 2))) {
      return cur - 2;
    }
    return cur - 1;
  }

  /// Steps one Unicode scalar forward from [utf16Offset], respecting surrogate
  /// pairs.
  static int nextCodePointOffset(String text, int utf16Offset) {
    final cur = clampUtf16Boundary(text, utf16Offset);
    if (cur >= text.length) {
      return text.length;
    }
    if (cur + 1 < text.length &&
        _isHighSurrogate(text.codeUnitAt(cur)) &&
        _isLowSurrogate(text.codeUnitAt(cur + 1))) {
      return cur + 2;
    }
    return cur + 1;
  }

  /// Builds an O(1) bidirectional lookup table for repeated conversions on [text].
  static UtfOffsetTable buildTable(String text) => UtfOffsetTable.fromText(text);

  static bool _isHighSurrogate(int cu) => cu >= 0xD800 && cu <= 0xDBFF;
  static bool _isLowSurrogate(int cu) => cu >= 0xDC00 && cu <= 0xDFFF;
}

/// Precomputed O(1) lookup table mapping UTF-8 byte offsets <-> UTF-16 code units.
class UtfOffsetTable {
  UtfOffsetTable._({
    required this.utf16Length,
    required this.utf8Length,
    required Int32List utf16ToUtf8Map,
    required Int32List utf8ToUtf16Map,
  }) : _utf16ToUtf8 = utf16ToUtf8Map,
       _utf8ToUtf16 = utf8ToUtf16Map;

  factory UtfOffsetTable.fromText(String text) {
    final utf16Len = text.length;
    final utf8Len = UtfOffsetConverter.utf8ByteLength(text);
    final u16ToU8 = Int32List(utf16Len + 1);
    final u8ToU16 = Int32List(utf8Len + 1);

    var byteOffset = 0;
    for (var i = 0; i < utf16Len; i++) {
      final cu = text.codeUnitAt(i);
      final int charBytes;
      final bool isSurrogatePair;
      if (cu <= 0x7F) {
        charBytes = 1;
        isSurrogatePair = false;
      } else if (cu <= 0x7FF) {
        charBytes = 2;
        isSurrogatePair = false;
      } else if (cu >= 0xD800 &&
          cu <= 0xDBFF &&
          i + 1 < utf16Len &&
          text.codeUnitAt(i + 1) >= 0xDC00 &&
          text.codeUnitAt(i + 1) <= 0xDFFF) {
        charBytes = 4;
        isSurrogatePair = true;
      } else {
        charBytes = 3;
        isSurrogatePair = false;
      }

      u16ToU8[i] = byteOffset;
      if (isSurrogatePair) {
        // Snap mid-surrogate queries to the pair's start byte.
        u16ToU8[i + 1] = byteOffset;
      }
      for (var b = 0; b < charBytes; b++) {
        u8ToU16[byteOffset + b] = i;
      }
      byteOffset += charBytes;
      if (isSurrogatePair) {
        i += 1;
      }
    }
    u16ToU8[utf16Len] = utf8Len;
    u8ToU16[utf8Len] = utf16Len;

    return UtfOffsetTable._(
      utf16Length: utf16Len,
      utf8Length: utf8Len,
      utf16ToUtf8Map: u16ToU8,
      utf8ToUtf16Map: u8ToU16,
    );
  }

  final int utf16Length;
  final int utf8Length;
  final Int32List _utf16ToUtf8;
  final Int32List _utf8ToUtf16;

  int toUtf8(int utf16Offset) {
    if (utf16Offset <= 0) {
      return 0;
    }
    if (utf16Offset >= utf16Length) {
      return utf8Length;
    }
    return _utf16ToUtf8[utf16Offset];
  }

  int toUtf16(int utf8Offset) {
    if (utf8Offset <= 0) {
      return 0;
    }
    if (utf8Offset >= utf8Length) {
      return utf16Length;
    }
    return _utf8ToUtf16[utf8Offset];
  }
}
