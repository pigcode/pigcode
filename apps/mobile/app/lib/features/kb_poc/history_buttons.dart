import 'package:flutter/material.dart';

import '../../app/theme.dart';
import 'document_model.dart';
import 'editor_controller.dart';

/// Undo availability may change on the first key of a typing burst. Update
/// the icons without animating or rebuilding the entire keyboard toolbar.
class KbHistoryButtons extends StatelessWidget {
  const KbHistoryButtons({
    super.key,
    required this.controller,
    required this.undoKey,
    required this.redoKey,
  });
  final KbEditorController controller;
  final Key undoKey, redoKey;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final editable = controller.mode != ViewMode.reading;
    Widget historyButton(
      Key id,
      String label,
      IconData icon,
      VoidCallback? press,
    ) {
      return Semantics(
        button: true,
        enabled: press != null,
        label: label,
        child: Tooltip(
          message: label,
          excludeFromSemantics: true,
          child: InkResponse(
            key: id,
            onTap: press,
            radius: 18,
            child: SizedBox(
              width: 38,
              height: 40,
              child: Icon(
                icon,
                size: 19,
                color: press == null ? colors.textMuted : colors.textPrimary,
              ),
            ),
          ),
        ),
      );
    }

    return ValueListenableBuilder(
      valueListenable: controller.history,
      builder: (context, current, _) => Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          historyButton(
            undoKey,
            '撤销',
            Icons.undo_rounded,
            editable && current.$1 ? controller.undo : null,
          ),
          historyButton(
            redoKey,
            '重做',
            Icons.redo_rounded,
            editable && current.$2 ? controller.redo : null,
          ),
        ],
      ),
    );
  }
}
