import 'package:flutter/material.dart';
import 'package:gpt_markdown/gpt_markdown.dart';

import '../state/connection.dart';

/// Semantic color & surface tokens extending Pigcode Desktop's RFC 04
/// Graphite Monochrome + 0.5px Hairline design system to iOS and Android.
@immutable
class PigcodeColors extends ThemeExtension<PigcodeColors> {
  const PigcodeColors({
    required this.brightness,
    required this.canvas,
    required this.elevated,
    required this.field,
    required this.codeInset,
    required this.hover,
    required this.selected,
    required this.hairline,
    required this.controlBorder,
    required this.focusBorder,
    required this.textPrimary,
    required this.textBody,
    required this.textSecondary,
    required this.textMuted,
    required this.primaryBg,
    required this.primaryFg,
    required this.success,
    required this.successTint,
    required this.warning,
    required this.warningTint,
    required this.warningBorder,
    required this.danger,
    required this.dangerTint,
    required this.dangerBorder,
    required this.selectionHighlight,
  });

  final Brightness brightness;
  final Color canvas;
  final Color elevated;
  final Color field;
  final Color codeInset;
  final Color hover;
  final Color selected;
  final Color hairline;
  final Color controlBorder;
  final Color focusBorder;
  final Color textPrimary;
  final Color textBody;
  final Color textSecondary;
  final Color textMuted;
  final Color primaryBg;
  final Color primaryFg;
  final Color success;
  final Color successTint;
  final Color warning;
  final Color warningTint;
  final Color warningBorder;
  final Color danger;
  final Color dangerTint;
  final Color dangerBorder;
  final Color selectionHighlight;

  bool get isDark => brightness == Brightness.dark;

  static const PigcodeColors light = PigcodeColors(
    brightness: Brightness.light,
    canvas: Color(0xFFFFFFFF),
    elevated: Color(0xFFFFFFFF),
    field: Color(0xFFF4F4F5),
    codeInset: Color(0xFFF6F6F7),
    hover: Color.fromRGBO(33, 33, 38, 0.045),
    selected: Color.fromRGBO(33, 33, 38, 0.075),
    hairline: Color.fromRGBO(33, 33, 38, 0.10),
    controlBorder: Color.fromRGBO(33, 33, 38, 0.14),
    focusBorder: Color(0xFF262626),
    textPrimary: Color(0xFF202020),
    textBody: Color(0xFF333333),
    textSecondary: Color(0xFF525258),
    textMuted: Color(0xFF65656B),
    primaryBg: Color(0xFF262626),
    primaryFg: Color(0xFFFFFFFF),
    success: Color(0xFF1E8A3E),
    successTint: Color.fromRGBO(30, 138, 62, 0.10),
    warning: Color(0xFFD97706),
    warningTint: Color.fromRGBO(217, 119, 6, 0.08),
    warningBorder: Color.fromRGBO(217, 119, 6, 0.24),
    danger: Color(0xFFE03131),
    dangerTint: Color.fromRGBO(224, 49, 49, 0.08),
    dangerBorder: Color.fromRGBO(224, 49, 49, 0.24),
    selectionHighlight: Color.fromRGBO(38, 38, 38, 0.14),
  );

  static const PigcodeColors dark = PigcodeColors(
    brightness: Brightness.dark,
    canvas: Color(0xFF1D1D1D),
    elevated: Color(0xFF222225),
    field: Color(0xFF242427),
    codeInset: Color(0xFF161618),
    hover: Color.fromRGBO(255, 255, 255, 0.045),
    selected: Color.fromRGBO(255, 255, 255, 0.075),
    hairline: Color.fromRGBO(255, 255, 255, 0.09),
    controlBorder: Color.fromRGBO(255, 255, 255, 0.14),
    focusBorder: Color(0xFFD4D4D4),
    textPrimary: Color(0xFFEDEDED),
    textBody: Color(0xFFD4D4D4),
    textSecondary: Color(0xFFAFAFB6),
    textMuted: Color(0xFF9E9EA5),
    primaryBg: Color(0xFFEDEDED),
    primaryFg: Color(0xFF181818),
    success: Color(0xFF4ADE80),
    successTint: Color.fromRGBO(74, 222, 128, 0.14),
    warning: Color(0xFFF59E0B),
    warningTint: Color.fromRGBO(245, 158, 11, 0.11),
    warningBorder: Color.fromRGBO(245, 158, 11, 0.28),
    danger: Color(0xFFF87171),
    dangerTint: Color.fromRGBO(248, 113, 113, 0.11),
    dangerBorder: Color.fromRGBO(248, 113, 113, 0.28),
    selectionHighlight: Color.fromRGBO(237, 237, 237, 0.20),
  );

  /// Resolves [PigcodeColors] from [context], falling back gracefully even when
  /// widgets are pumped inside a default `MaterialApp` during tests.
  static PigcodeColors of(BuildContext context) {
    final ext = Theme.of(context).extension<PigcodeColors>();
    if (ext != null) {
      return ext;
    }
    return Theme.of(context).brightness == Brightness.dark ? dark : light;
  }

  /// Semantic dot color for a [ConnectionBadge].
  Color connectionDotColor(ConnectionBadge badge) {
    return switch (badge) {
      ConnectionBadge.lan || ConnectionBadge.relay => success,
      ConnectionBadge.awaitingApproval => warning,
      ConnectionBadge.revoked || ConnectionBadge.incompatible => danger,
      ConnectionBadge.connecting || ConnectionBadge.offline => textMuted,
    };
  }

  /// Whether a [ConnectionBadge] dot should render as an outline ring instead of
  /// a solid fill.
  bool connectionDotHollow(ConnectionBadge badge) {
    return badge == ConnectionBadge.offline ||
        badge == ConnectionBadge.connecting;
  }

  /// Monochrome `GptMarkdownStyleSheet` matching Pigcode's unboxed 15/24
  /// transcript typography and `#F6F6F7` / `#161618` code inset surface.
  GptMarkdownStyleSheet markdownStyleSheet() {
    return GptMarkdownStyleSheet(
      inlineCode: InlineCodeStyle(
        color: textPrimary,
        backgroundColor: codeInset,
        borderColor: hairline,
        borderWidth: 0.5,
        borderRadius: const Radius.circular(4),
        fontSizeFactor: 0.88,
      ),
      codeBlock: CodeBlockStyle(
        backgroundColor: codeInset,
        borderColor: hairline,
        borderWidth: 0.5,
        borderRadius: const Radius.circular(10),
        padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
        headerPadding: const EdgeInsets.fromLTRB(12, 6, 8, 2),
        fontSize: 12.5,
        textColor: textPrimary,
        showLanguageLabel: true,
        languageStyle: TextStyle(
          fontSize: 11.5,
          fontWeight: FontWeight.w500,
          color: textMuted,
        ),
        showCopyButton: true,
        copyLabel: '复制',
        copiedLabel: '已复制',
      ),
      blockQuote: BlockQuoteStyle(
        barWidth: 2,
        barColor: controlBorder,
        barRadius: const Radius.circular(1),
        padding: const EdgeInsets.only(left: 12),
        textStyle: TextStyle(color: textSecondary),
      ),
      hr: HrStyle(
        thickness: 0.5,
        color: hairline,
        padding: const EdgeInsets.symmetric(vertical: 12),
      ),
      link: LinkStyle(color: textPrimary, decoration: TextDecoration.underline),
    );
  }

  @override
  PigcodeColors copyWith({
    Brightness? brightness,
    Color? canvas,
    Color? elevated,
    Color? field,
    Color? codeInset,
    Color? hover,
    Color? selected,
    Color? hairline,
    Color? controlBorder,
    Color? focusBorder,
    Color? textPrimary,
    Color? textBody,
    Color? textSecondary,
    Color? textMuted,
    Color? primaryBg,
    Color? primaryFg,
    Color? success,
    Color? successTint,
    Color? warning,
    Color? warningTint,
    Color? warningBorder,
    Color? danger,
    Color? dangerTint,
    Color? dangerBorder,
    Color? selectionHighlight,
  }) {
    return PigcodeColors(
      brightness: brightness ?? this.brightness,
      canvas: canvas ?? this.canvas,
      elevated: elevated ?? this.elevated,
      field: field ?? this.field,
      codeInset: codeInset ?? this.codeInset,
      hover: hover ?? this.hover,
      selected: selected ?? this.selected,
      hairline: hairline ?? this.hairline,
      controlBorder: controlBorder ?? this.controlBorder,
      focusBorder: focusBorder ?? this.focusBorder,
      textPrimary: textPrimary ?? this.textPrimary,
      textBody: textBody ?? this.textBody,
      textSecondary: textSecondary ?? this.textSecondary,
      textMuted: textMuted ?? this.textMuted,
      primaryBg: primaryBg ?? this.primaryBg,
      primaryFg: primaryFg ?? this.primaryFg,
      success: success ?? this.success,
      successTint: successTint ?? this.successTint,
      warning: warning ?? this.warning,
      warningTint: warningTint ?? this.warningTint,
      warningBorder: warningBorder ?? this.warningBorder,
      danger: danger ?? this.danger,
      dangerTint: dangerTint ?? this.dangerTint,
      dangerBorder: dangerBorder ?? this.dangerBorder,
      selectionHighlight: selectionHighlight ?? this.selectionHighlight,
    );
  }

  @override
  PigcodeColors lerp(ThemeExtension<PigcodeColors>? other, double t) {
    if (other is! PigcodeColors) {
      return this;
    }
    return PigcodeColors(
      brightness: t < 0.5 ? brightness : other.brightness,
      canvas: Color.lerp(canvas, other.canvas, t)!,
      elevated: Color.lerp(elevated, other.elevated, t)!,
      field: Color.lerp(field, other.field, t)!,
      codeInset: Color.lerp(codeInset, other.codeInset, t)!,
      hover: Color.lerp(hover, other.hover, t)!,
      selected: Color.lerp(selected, other.selected, t)!,
      hairline: Color.lerp(hairline, other.hairline, t)!,
      controlBorder: Color.lerp(controlBorder, other.controlBorder, t)!,
      focusBorder: Color.lerp(focusBorder, other.focusBorder, t)!,
      textPrimary: Color.lerp(textPrimary, other.textPrimary, t)!,
      textBody: Color.lerp(textBody, other.textBody, t)!,
      textSecondary: Color.lerp(textSecondary, other.textSecondary, t)!,
      textMuted: Color.lerp(textMuted, other.textMuted, t)!,
      primaryBg: Color.lerp(primaryBg, other.primaryBg, t)!,
      primaryFg: Color.lerp(primaryFg, other.primaryFg, t)!,
      success: Color.lerp(success, other.success, t)!,
      successTint: Color.lerp(successTint, other.successTint, t)!,
      warning: Color.lerp(warning, other.warning, t)!,
      warningTint: Color.lerp(warningTint, other.warningTint, t)!,
      warningBorder: Color.lerp(warningBorder, other.warningBorder, t)!,
      danger: Color.lerp(danger, other.danger, t)!,
      dangerTint: Color.lerp(dangerTint, other.dangerTint, t)!,
      dangerBorder: Color.lerp(dangerBorder, other.dangerBorder, t)!,
      selectionHighlight: Color.lerp(
        selectionHighlight,
        other.selectionHighlight,
        t,
      )!,
    );
  }
}

/// Pigcode Mobile theme built purely from Graphite Monochrome tokens with zero
/// Material 3 blue-purple seed tinting.
abstract final class PigcodeTheme {
  static ThemeData light() => _buildTheme(PigcodeColors.light);

  static ThemeData dark() => _buildTheme(PigcodeColors.dark);

  static ThemeData _buildTheme(PigcodeColors c) {
    final colorScheme = ColorScheme(
      brightness: c.brightness,
      primary: c.primaryBg,
      onPrimary: c.primaryFg,
      primaryContainer: c.field,
      onPrimaryContainer: c.textPrimary,
      secondary: c.textSecondary,
      onSecondary: c.canvas,
      secondaryContainer: c.field,
      onSecondaryContainer: c.textPrimary,
      tertiary: c.textSecondary,
      onTertiary: c.canvas,
      tertiaryContainer: c.field,
      onTertiaryContainer: c.textPrimary,
      error: c.danger,
      onError: c.isDark ? const Color(0xFF181818) : const Color(0xFFFFFFFF),
      errorContainer: c.dangerTint,
      onErrorContainer: c.danger,
      surface: c.canvas,
      onSurface: c.textPrimary,
      onSurfaceVariant: c.textSecondary,
      surfaceContainerLowest: c.canvas,
      surfaceContainerLow: c.field,
      surfaceContainer: c.field,
      surfaceContainerHigh: c.codeInset,
      surfaceContainerHighest: c.selected,
      outline: c.controlBorder,
      outlineVariant: c.hairline,
      shadow: Colors.black,
      scrim: Colors.black.withValues(alpha: c.isDark ? 0.55 : 0.28),
      inverseSurface: c.primaryBg,
      onInverseSurface: c.primaryFg,
      inversePrimary: c.primaryFg,
      surfaceTint: Colors.transparent,
    );

    final baseTextTheme = ThemeData(
      useMaterial3: true,
      brightness: c.brightness,
    ).textTheme;

    final textTheme = baseTextTheme.copyWith(
      headlineSmall: TextStyle(
        fontSize: 22,
        height: 28 / 22,
        fontWeight: FontWeight.w500,
        color: c.textPrimary,
        letterSpacing: -0.2,
      ),
      titleLarge: TextStyle(
        fontSize: 18,
        height: 24 / 18,
        fontWeight: FontWeight.w600,
        color: c.textPrimary,
        letterSpacing: -0.15,
      ),
      titleMedium: TextStyle(
        fontSize: 16,
        height: 22 / 16,
        fontWeight: FontWeight.w500,
        color: c.textPrimary,
      ),
      titleSmall: TextStyle(
        fontSize: 14,
        height: 20 / 14,
        fontWeight: FontWeight.w500,
        color: c.textPrimary,
      ),
      bodyLarge: TextStyle(
        fontSize: 15,
        height: 24 / 15,
        fontWeight: FontWeight.w400,
        color: c.textBody,
      ),
      bodyMedium: TextStyle(
        fontSize: 14,
        height: 20 / 14,
        fontWeight: FontWeight.w400,
        color: c.textBody,
      ),
      bodySmall: TextStyle(
        fontSize: 12.5,
        height: 18 / 12.5,
        fontWeight: FontWeight.w400,
        color: c.textSecondary,
      ),
      labelLarge: TextStyle(
        fontSize: 13.5,
        height: 18 / 13.5,
        fontWeight: FontWeight.w500,
        color: c.textPrimary,
      ),
      labelMedium: TextStyle(
        fontSize: 12,
        height: 16 / 12,
        fontWeight: FontWeight.w500,
        color: c.textSecondary,
      ),
      labelSmall: TextStyle(
        fontSize: 11,
        height: 14 / 11,
        fontWeight: FontWeight.w400,
        color: c.textMuted,
      ),
    );

    return ThemeData(
      useMaterial3: true,
      brightness: c.brightness,
      colorScheme: colorScheme,
      extensions: <ThemeExtension<dynamic>>[c],
      scaffoldBackgroundColor: c.canvas,
      canvasColor: c.canvas,
      splashColor: c.hover,
      highlightColor: c.hover,
      hoverColor: c.hover,
      focusColor: c.selected,
      textTheme: textTheme,
      textSelectionTheme: TextSelectionThemeData(
        cursorColor: c.primaryBg,
        selectionColor: c.selectionHighlight,
        selectionHandleColor: c.primaryBg,
      ),
      appBarTheme: AppBarTheme(
        centerTitle: false,
        elevation: 0,
        scrolledUnderElevation: 0,
        backgroundColor: c.canvas,
        foregroundColor: c.textPrimary,
        surfaceTintColor: Colors.transparent,
        titleSpacing: 16,
        toolbarHeight: 52,
        shape: Border(bottom: BorderSide(color: c.hairline, width: 0.5)),
        iconTheme: IconThemeData(color: c.textPrimary, size: 20),
        titleTextStyle: TextStyle(
          color: c.textPrimary,
          fontSize: 16,
          fontWeight: FontWeight.w600,
          letterSpacing: -0.1,
        ),
      ),
      dividerTheme: DividerThemeData(
        color: c.hairline,
        thickness: 0.5,
        space: 0.5,
      ),
      cardTheme: CardThemeData(
        elevation: 0,
        margin: EdgeInsets.zero,
        color: c.canvas,
        surfaceTintColor: Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: c.hairline, width: 0.5),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          elevation: 0,
          backgroundColor: c.primaryBg,
          foregroundColor: c.primaryFg,
          disabledBackgroundColor: c.selected,
          disabledForegroundColor: c.textMuted,
          shape: const StadiumBorder(),
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
          minimumSize: const Size(0, 38),
          textStyle: const TextStyle(
            fontSize: 13.5,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          elevation: 0,
          foregroundColor: c.textPrimary,
          disabledForegroundColor: c.textMuted,
          side: BorderSide(color: c.controlBorder, width: 0.5),
          shape: const StadiumBorder(),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          minimumSize: const Size(0, 38),
          textStyle: const TextStyle(
            fontSize: 13.5,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
      textButtonTheme: TextButtonThemeData(
        style: TextButton.styleFrom(
          foregroundColor: c.textSecondary,
          shape: const StadiumBorder(),
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          minimumSize: const Size(0, 34),
          textStyle: const TextStyle(
            fontSize: 13.5,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
      iconButtonTheme: IconButtonThemeData(
        style: IconButton.styleFrom(
          foregroundColor: c.textPrimary,
          disabledForegroundColor: c.textMuted,
          hoverColor: c.hover,
          highlightColor: c.hover,
        ),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return c.primaryFg;
          }
          return c.canvas;
        }),
        trackColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return c.primaryBg;
          }
          return c.selected;
        }),
        trackOutlineColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return Colors.transparent;
          }
          return c.controlBorder;
        }),
        trackOutlineWidth: const WidgetStatePropertyAll<double>(0.5),
      ),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: c.field,
        hintStyle: TextStyle(color: c.textMuted, fontSize: 14),
        labelStyle: TextStyle(color: c.textSecondary, fontSize: 13),
        floatingLabelStyle: TextStyle(color: c.textPrimary, fontSize: 12),
        contentPadding: const EdgeInsets.symmetric(
          horizontal: 14,
          vertical: 11,
        ),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: c.hairline, width: 0.5),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: c.hairline, width: 0.5),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: c.focusBorder, width: 1),
        ),
        errorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: c.danger, width: 0.8),
        ),
      ),
      bottomSheetTheme: BottomSheetThemeData(
        backgroundColor: c.elevated,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        dragHandleColor: c.controlBorder,
        dragHandleSize: const Size(36, 4),
        shape: RoundedRectangleBorder(
          borderRadius: const BorderRadius.vertical(top: Radius.circular(20)),
          side: BorderSide(color: c.hairline, width: 0.5),
        ),
      ),
      dialogTheme: DialogThemeData(
        backgroundColor: c.elevated,
        surfaceTintColor: Colors.transparent,
        elevation: 6,
        shadowColor: Colors.black.withValues(alpha: c.isDark ? 0.5 : 0.14),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(color: c.hairline, width: 0.5),
        ),
        titleTextStyle: TextStyle(
          color: c.textPrimary,
          fontSize: 16,
          fontWeight: FontWeight.w600,
        ),
        contentTextStyle: TextStyle(
          color: c.textSecondary,
          fontSize: 14,
          height: 1.5,
        ),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: c.elevated,
        surfaceTintColor: Colors.transparent,
        elevation: 4,
        shadowColor: Colors.black.withValues(alpha: c.isDark ? 0.5 : 0.12),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: c.hairline, width: 0.5),
        ),
        textStyle: TextStyle(
          color: c.textPrimary,
          fontSize: 14,
          fontWeight: FontWeight.w400,
        ),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: c.primaryBg,
        contentTextStyle: TextStyle(color: c.primaryFg, fontSize: 13),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
      ),
      progressIndicatorTheme: ProgressIndicatorThemeData(
        color: c.primaryBg,
        linearTrackColor: c.selected,
      ),
    );
  }
}

/// 0.5px hairline divider shared across lists, sheets, and grouped sections.
class PigcodeHairline extends StatelessWidget {
  const PigcodeHairline({super.key, this.indent = 0, this.endIndent = 0});

  final double indent;
  final double endIndent;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: EdgeInsets.only(left: indent, right: endIndent),
      child: Container(height: 0.5, color: c.hairline),
    );
  }
}

/// Restrained 6px semantic status dot (filled for active/alert states, hollow
/// ring for offline/idle states).
class PigcodeStatusDot extends StatelessWidget {
  const PigcodeStatusDot({
    super.key,
    required this.color,
    this.hollow = false,
    this.size = 6,
  });

  final Color color;
  final bool hollow;
  final double size;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: hollow ? Colors.transparent : color,
        shape: BoxShape.circle,
        border: hollow ? Border.all(color: color, width: 1.2) : null,
      ),
    );
  }
}

/// ChatGPT-style flat hairline group header: medium title + optional trailing
/// metadata/action + 8px spacing + full-width 0.5px hairline.
class PigcodeSectionHeader extends StatelessWidget {
  const PigcodeSectionHeader({
    super.key,
    required this.title,
    this.trailing,
    this.leading,
    this.padding = const EdgeInsets.fromLTRB(16, 18, 16, 0),
  });

  final String title;
  final Widget? leading;
  final Widget? trailing;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: padding,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              if (leading != null) ...<Widget>[
                leading!,
                const SizedBox(width: 6),
              ],
              Expanded(
                child: Text(
                  title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                    color: c.textPrimary,
                  ),
                ),
              ),
              ?trailing,
            ],
          ),
          const SizedBox(height: 8),
          const PigcodeHairline(),
        ],
      ),
    );
  }
}

/// Quiet monochrome inline pill toggle used for filters and 2-3 choice switchers.
class PigcodeInlineChoiceBar<T> extends StatelessWidget {
  const PigcodeInlineChoiceBar({
    super.key,
    required this.options,
    required this.selected,
    required this.onChanged,
  });

  final List<({T value, String label, IconData? icon})> options;
  final T selected;
  final ValueChanged<T> onChanged;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(
        color: c.field,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.hairline, width: 0.5),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          final scaler = MediaQuery.textScalerOf(context);
          final direction = Directionality.of(context);
          final itemWidth = constraints.maxWidth / options.length;
          final stack = options.any((opt) {
            final labelWidth = TextPainter.computeWidth(
              text: TextSpan(
                text: opt.label,
                style: DefaultTextStyle.of(
                  context,
                ).style.merge(_InlineChoiceItem.textStyle),
              ),
              textDirection: direction,
              textScaler: scaler,
              maxLines: 1,
            );
            return labelWidth + 22 + (opt.icon == null ? 0 : 20) > itemWidth;
          });
          final children = [
            for (final opt in options)
              _InlineChoiceItem(
                label: opt.label,
                icon: opt.icon,
                selected: opt.value == selected,
                onTap: () => onChanged(opt.value),
              ),
          ];
          if (stack) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: children,
            );
          }
          return Row(
            children: [for (final item in children) Expanded(child: item)],
          );
        },
      ),
    );
  }
}

class _InlineChoiceItem extends StatelessWidget {
  const _InlineChoiceItem({
    required this.label,
    required this.icon,
    required this.selected,
    required this.onTap,
  });

  static const textStyle = TextStyle(fontSize: 13, fontWeight: FontWeight.w500);
  final String label;
  final IconData? icon;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Semantics(
      button: true,
      selected: selected,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 140),
          curve: Curves.easeOut,
          constraints: const BoxConstraints(minHeight: 40),
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(
            color: selected ? c.elevated : Colors.transparent,
            borderRadius: BorderRadius.circular(7.5),
            border: selected ? Border.all(color: c.hairline, width: 0.5) : null,
          ),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: <Widget>[
              if (icon != null) ...<Widget>[
                Icon(
                  icon,
                  size: 15,
                  color: selected ? c.textPrimary : c.textMuted,
                ),
                const SizedBox(width: 5),
              ],
              Flexible(
                child: Text(
                  label,
                  textAlign: TextAlign.center,
                  style: textStyle.copyWith(
                    color: selected ? c.textPrimary : c.textMuted,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Restrained monochrome status indicator showing a 6px semantic dot + quiet label.
class ConnectionStatusChip extends StatelessWidget {
  const ConnectionStatusChip({
    super.key,
    required this.badge,
    this.onTap,
    this.showBorder = true,
  });

  final ConnectionBadge badge;
  final VoidCallback? onTap;
  final bool showBorder;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final dotColor = c.connectionDotColor(badge);
    final hollow = c.connectionDotHollow(badge);

    final child = Container(
      padding: EdgeInsets.symmetric(
        horizontal: showBorder ? 9 : 4,
        vertical: showBorder ? 4 : 2,
      ),
      decoration: showBorder
          ? BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(999),
              border: Border.all(color: c.hairline, width: 0.5),
            )
          : null,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          PigcodeStatusDot(color: dotColor, hollow: hollow, size: 6),
          const SizedBox(width: 6),
          Text(
            badge.label,
            style: TextStyle(
              fontSize: 11.5,
              fontWeight: FontWeight.w500,
              color: c.textSecondary,
            ),
          ),
        ],
      ),
    );

    if (onTap == null) {
      return child;
    }
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(999),
      child: child,
    );
  }
}
