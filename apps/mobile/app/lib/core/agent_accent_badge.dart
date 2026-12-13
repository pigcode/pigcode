import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../app/theme.dart';
import 'formatters.dart';

final RegExp _hexRgbPattern = RegExp(r'^#?([0-9a-fA-F]{6})$');
final RegExp _hexShortPattern = RegExp(r'^#?([0-9a-fA-F]{3})$');

/// Safely parses a `#RRGGBB` (or `#RGB`) accent color string into a [Color].
///
/// Returns `null` when [raw] is empty or malformed so callers fall back cleanly
/// to Pigcode's monochrome graphite palette.
Color? parseHexAccentColor(String? raw) {
  final trimmed = raw?.trim();
  if (trimmed == null || trimmed.isEmpty) {
    return null;
  }
  final fullMatch = _hexRgbPattern.firstMatch(trimmed);
  if (fullMatch != null) {
    final hex = fullMatch.group(1)!;
    final value = int.tryParse(hex, radix: 16);
    if (value != null) {
      return Color(0xFF000000 | value);
    }
  }
  final shortMatch = _hexShortPattern.firstMatch(trimmed);
  if (shortMatch != null) {
    final s = shortMatch.group(1)!;
    final expanded = '${s[0]}${s[0]}${s[1]}${s[1]}${s[2]}${s[2]}';
    final value = int.tryParse(expanded, radix: 16);
    if (value != null) {
      return Color(0xFF000000 | value);
    }
  }
  return null;
}

/// Resolves a crisp single-character typographic emblem for an Agent instance.
String resolveAgentEmblem({
  String? driverKind,
  String? presetId,
  String? agentId,
  String? displayName,
}) {
  final kind = driverKind?.trim();
  if (kind != null && kind.isNotEmpty) {
    return switch (kind) {
      'codex' => 'X',
      'claudeAgent' => 'C',
      'cursor' => 'G',
      'opencode' => 'O',
      'antigravity' => 'A',
      'muse' => 'M',
      'pi' => 'P',
      'fx' => 'F',
      'kiro' => 'K',
      _ => _initial(displayName, agentId),
    };
  }
  final key = (presetId?.trim().isNotEmpty == true ? presetId : agentId)
      ?.trim()
      .toLowerCase();
  if (key != null && key.isNotEmpty) {
    if (key.contains('antigravity') || key == 'agy') {
      return 'A';
    }
    if (key.contains('claude')) {
      return 'C';
    }
    if (key.contains('codex')) {
      return 'X';
    }
    if (key.contains('gemini')) {
      return 'G';
    }
    if (key.contains('opencode')) {
      return 'O';
    }
    if (key.contains('cursor')) {
      return 'R';
    }
  }
  return _initial(displayName, agentId);
}

String _initial(String? displayName, String? agentId) {
  final fallback = (displayName?.trim().isNotEmpty == true
      ? displayName!.trim()
      : (agentId?.trim() ?? ''));
  if (fallback.isEmpty) {
    return 'A';
  }
  return fallback.characters.first.toUpperCase();
}

/// Resolves the concise display label for a thread's Agent instance.
String resolveInstanceDisplayLabel({
  AgentInstanceOption? instance,
  String? fallbackAgentId,
  Iterable<AgentInstanceOption> choices = const [],
}) {
  if (instance != null && instance.displayName.trim().isNotEmpty) {
    final name = instance.displayName.trim();
    final duplicate = choices.any(
      (entry) => entry.id != instance.id && entry.displayName.trim() == name,
    );
    return duplicate ? '$name · ${instance.id}' : name;
  }
  return formatAgentDisplayName(fallbackAgentId);
}

/// Reusable monochrome Agent emblem with an optional 6px corner accent color dot.
///
/// Preserves Pigcode's Graphite Monochrome + 0.5px Hairline aesthetic while
/// visually distinguishing multiple instances of the same Agent family.
class AgentAccentBadge extends StatelessWidget {
  const AgentAccentBadge({
    super.key,
    this.driverKind,
    this.agentId,
    this.presetId,
    this.displayName,
    this.accentColor,
    this.size = 18,
    this.dotSize = 6,
    this.ringColor,
  });

  factory AgentAccentBadge.fromInstance(
    AgentInstanceOption instance, {
    Key? key,
    double size = 18,
    double dotSize = 6,
    Color? ringColor,
  }) {
    return AgentAccentBadge(
      key: key,
      driverKind: instance.driverKind,
      agentId: instance.agentId,
      presetId: instance.presetId,
      displayName: instance.displayName,
      accentColor: instance.accentColor,
      size: size,
      dotSize: dotSize,
      ringColor: ringColor,
    );
  }

  final String? driverKind;
  final String? agentId;
  final String? presetId;
  final String? displayName;
  final String? accentColor;
  final double size;
  final double dotSize;
  final Color? ringColor;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final parsedAccent = parseHexAccentColor(accentColor);
    final emblem = resolveAgentEmblem(
      driverKind: driverKind,
      presetId: presetId,
      agentId: agentId,
      displayName: displayName,
    );
    final radius = (size * 0.28).clamp(4.0, 6.0);

    return SizedBox(
      width: size + (parsedAccent != null ? 2 : 0),
      height: size + (parsedAccent != null ? 1 : 0),
      child: Stack(
        clipBehavior: Clip.none,
        children: <Widget>[
          Container(
            width: size,
            height: size,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(radius),
              border: Border.all(color: c.controlBorder, width: 0.5),
            ),
            child: Text(
              emblem,
              style: TextStyle(
                fontSize: (size * 0.56).clamp(9.5, 13.0),
                height: 1.0,
                fontWeight: FontWeight.w600,
                color: c.textSecondary,
              ),
            ),
          ),
          if (parsedAccent != null)
            Positioned(
              right: -1,
              bottom: -1,
              child: Container(
                key: ValueKey<String>(
                  'agent-accent-dot-${accentColor!.trim().toLowerCase()}',
                ),
                width: dotSize + 2,
                height: dotSize + 2,
                decoration: BoxDecoration(
                  color: ringColor ?? c.canvas,
                  shape: BoxShape.circle,
                ),
                alignment: Alignment.center,
                child: Container(
                  width: dotSize,
                  height: dotSize,
                  decoration: BoxDecoration(
                    color: parsedAccent,
                    shape: BoxShape.circle,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
