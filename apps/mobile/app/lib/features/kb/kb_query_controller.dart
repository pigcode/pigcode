import 'package:flutter/widgets.dart';

/// A filter should keep displaying its previous results while the user
/// chooses an IME candidate. Committing can change only the composing range,
/// so listen to the editing value instead of TextField.onChanged.
class KbQueryController extends TextEditingController {
  KbQueryController(this.onCommit) {
    addListener(_update);
  }

  final ValueChanged<String> onCommit;
  String _query = '';
  String get query => _query;
  bool get composing => !value.composing.isCollapsed;

  void _update() {
    if (composing || text == _query) return;
    _query = text;
    onCommit(_query);
  }

  /// Populate a saved filter or reset a closing panel without starting a
  /// second request. The caller already applies the complete set of filters.
  void reset([String query = '']) {
    _query = query;
    value = TextEditingValue(
      text: query,
      selection: TextSelection.collapsed(offset: query.length),
    );
  }
}
