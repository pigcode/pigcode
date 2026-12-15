import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/material.dart';

import '../../app/theme.dart';
import 'document_model.dart';
import 'markdown_parser.dart';

/// Semantic inline/block styles matching `fixtures/kb_live_preview` schema v1.
enum SpanStyle {
  heading1('heading_1'),
  heading2('heading_2'),
  heading3('heading_3'),
  heading4('heading_4'),
  heading5('heading_5'),
  heading6('heading_6'),
  bold('bold'),
  italic('italic'),
  strikethrough('strikethrough'),
  highlight('highlight'),
  inlineCode('inline_code'),
  inlineMath('inline_math'),
  mathBlock('math_block'),
  codeBlock('code_block'),
  codeFenceMarker('code_fence_marker'),
  wikilink('wikilink'),
  wikilinkRaw('wikilink_raw'),
  embed('embed'),
  embedRaw('embed_raw'),
  link('link'),
  tag('tag'),
  syntaxMarker('syntax_marker'),
  listMarker('list_marker'),
  taskCheckbox('task_checkbox'),
  taskDone('task_done'),
  blockquote('blockquote'),
  calloutHeader('callout_header'),
  calloutTitle('callout_title'),
  tableHeader('table_header'),
  tableDelimiter('table_delimiter');

  const SpanStyle(this.wireName);
  final String wireName;
}

/// Atomic replacement kinds matching `fixtures/kb_live_preview` schema v1.
enum ReplacementKind {
  wikilinkAlias('wikilink_alias'),
  embedImage('embed_image'),
  embedNote('embed_note'),
  taskUnchecked('task_unchecked'),
  taskChecked('task_checked'),
  bullet('bullet');

  const ReplacementKind(this.wireName);
  final String wireName;
}

/// Line-level background / gutter fill kinds matching `fixtures/kb_live_preview` schema v1.
enum LineFillKind {
  quoteBar('quote_bar'),
  calloutBar('callout_bar'),
  codeBlock('code_block'),
  mathBlock('math_block');

  const LineFillKind(this.wireName);
  final String wireName;
}

/// Link kinds matching `fixtures/kb_live_preview` schema v1.
enum ProjectedLinkKind {
  wikilink('wikilink'),
  embed('embed'),
  external('external'),
  tag('tag');

  const ProjectedLinkKind(this.wireName);
  final String wireName;
}

/// Rich widget rendering category matching `fixtures/kb_live_preview` schema v1.
enum WidgetBlockKind {
  text('text'),
  table('table'),
  callout('callout'),
  embedImage('embed_image'),
  embedNote('embed_note'),
  mathBlock('math_block'),
  mermaidBlock('mermaid_block'),
  thematicBreak('thematic_break');

  const WidgetBlockKind(this.wireName);
  final String wireName;
}

@immutable
class ProjectedSpan {
  const ProjectedSpan({required this.range, required this.style});

  final SourceRange range;
  final SpanStyle style;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is ProjectedSpan && range == other.range && style == other.style;

  @override
  int get hashCode => Object.hash(range, style);

  @override
  String toString() => 'ProjectedSpan($range, ${style.wireName})';
}

@immutable
class ProjectedReplacement {
  const ProjectedReplacement({
    required this.range,
    required this.displayText,
    required this.kind,
    this.style,
  });

  final SourceRange range;
  final String displayText;
  final ReplacementKind kind;
  final SpanStyle? style;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is ProjectedReplacement &&
          range == other.range &&
          displayText == other.displayText &&
          kind == other.kind;

  @override
  int get hashCode => Object.hash(range, displayText, kind);

  @override
  String toString() =>
      'ProjectedReplacement($range -> "$displayText" (${kind.wireName}))';
}

@immutable
class ProjectedLineFill {
  const ProjectedLineFill({
    required this.range,
    required this.kind,
    this.depth,
    this.calloutType,
  });

  final SourceRange range;
  final LineFillKind kind;
  final int? depth;
  final String? calloutType;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is ProjectedLineFill &&
          range == other.range &&
          kind == other.kind &&
          depth == other.depth &&
          calloutType == other.calloutType;

  @override
  int get hashCode => Object.hash(range, kind, depth, calloutType);
}

@immutable
class ProjectedLink {
  const ProjectedLink({
    required this.range,
    required this.target,
    required this.kind,
    this.alias,
  });

  final SourceRange range;
  final String target;
  final ProjectedLinkKind kind;
  final String? alias;

  bool get isWikilink => kind == ProjectedLinkKind.wikilink;
  bool get isEmbed => kind == ProjectedLinkKind.embed;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is ProjectedLink &&
          range == other.range &&
          target == other.target &&
          kind == other.kind;

  @override
  int get hashCode => Object.hash(range, target, kind);
}

/// Deterministic pure-function output of [projectBlock] matching ADR-0004 &
/// `fixtures/kb_live_preview` schema v1.
@immutable
class BlockProjection {
  const BlockProjection({
    required this.kind,
    required this.active,
    required this.spans,
    required this.concealed,
    required this.replacements,
    required this.lineFills,
    required this.strikes,
    required this.links,
    required this.widgetKind,
  });

  final BlockKind kind;
  final bool active;
  final List<ProjectedSpan> spans;
  final List<SourceRange> concealed;
  final List<ProjectedReplacement> replacements;
  final List<ProjectedLineFill> lineFills;
  final List<SourceRange> strikes;
  final List<ProjectedLink> links;
  final WidgetBlockKind widgetKind;
}

/// Pure projection function matching `pigcode-kb::project_block` 100%.
BlockProjection projectBlock(
  BlockNode block,
  SourceRange? activeSelectionUtf16,
  ViewMode mode,
) {
  final isSourceMode = mode == ViewMode.source;
  final isReadingMode = mode == ViewMode.reading;
  final isBlockActive = !isReadingMode && activeSelectionUtf16 != null;
  final effectiveSelection = isReadingMode ? null : activeSelectionUtf16;

  final spans = <ProjectedSpan>[];
  final concealed = <SourceRange>[];
  final replacements = <ProjectedReplacement>[];
  final lineFills = <ProjectedLineFill>[];
  final strikes = <SourceRange>[];
  final links = <ProjectedLink>[];

  final widgetKind = _resolveWidgetKind(block, isBlockActive, mode);
  final src = block.source;
  final srcLen = src.length;

  switch (block.kind) {
    case BlockKind.heading:
      final prefixEnd = block.metadata.prefixEndUtf16.clamp(0, srcLen);
      final headingStyle = _headingStyleForLevel(block.metadata.headingLevel);
      if (isSourceMode || isBlockActive) {
        if (prefixEnd > 0) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(0, prefixEnd),
              style: SpanStyle.syntaxMarker,
            ),
          );
        }
        if (srcLen > 0) {
          spans.add(
            ProjectedSpan(range: SourceRange(0, srcLen), style: headingStyle),
          );
        }
      } else {
        if (prefixEnd > 0) {
          concealed.add(SourceRange(0, prefixEnd));
        }
        if (prefixEnd < srcLen) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(prefixEnd, srcLen),
              style: headingStyle,
            ),
          );
        }
      }

    case BlockKind.listItem:
      final indent = block.metadata.indent.clamp(0, srcLen);
      final markerEnd = block.metadata.markerEndUtf16.clamp(indent, srcLen);
      final prefixEnd = block.metadata.prefixEndUtf16.clamp(markerEnd, srcLen);
      final markerRange = SourceRange(indent, markerEnd);
      final prefixActiveRange = SourceRange(indent, prefixEnd);
      final prefixActive =
          isSourceMode ||
          (effectiveSelection != null &&
              prefixActiveRange.intersectsClosed(
                effectiveSelection.start,
                effectiveSelection.end,
              ));

      if (block.isTaskItem) {
        final checked = block.metadata.taskChecked ?? false;
        if (prefixActive) {
          if (!markerRange.isEmpty) {
            spans.add(
              ProjectedSpan(range: markerRange, style: SpanStyle.syntaxMarker),
            );
          }
        } else if (!markerRange.isEmpty) {
          replacements.add(
            ProjectedReplacement(
              range: markerRange,
              displayText: checked ? '☑' : '☐',
              kind: checked
                  ? ReplacementKind.taskChecked
                  : ReplacementKind.taskUnchecked,
              style: SpanStyle.taskCheckbox,
            ),
          );
          spans.add(
            ProjectedSpan(range: markerRange, style: SpanStyle.taskCheckbox),
          );
        }
        if (checked && prefixEnd < srcLen) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(prefixEnd, srcLen),
              style: SpanStyle.taskDone,
            ),
          );
        }
      } else {
        if (prefixActive) {
          if (!markerRange.isEmpty) {
            spans.add(
              ProjectedSpan(range: markerRange, style: SpanStyle.syntaxMarker),
            );
          }
        } else if (!markerRange.isEmpty) {
          if (!block.metadata.listOrdered) {
            replacements.add(
              ProjectedReplacement(
                range: markerRange,
                displayText: '•',
                kind: ReplacementKind.bullet,
                style: SpanStyle.listMarker,
              ),
            );
          }
          spans.add(
            ProjectedSpan(range: markerRange, style: SpanStyle.listMarker),
          );
        }
      }

    case BlockKind.blockquote:
      var offset = 0;
      for (final line in src.split('\n')) {
        final lineEnd = offset + line.length;
        final (depth, prefixLen) = MarkdownBlockParser.quotePrefixInfoForLine(
          line,
        );
        if (!isSourceMode) {
          lineFills.add(
            ProjectedLineFill(
              range: SourceRange(offset, lineEnd),
              kind: LineFillKind.quoteBar,
              depth: depth,
            ),
          );
        }
        final lineRange = SourceRange(offset, lineEnd);
        final lineActive =
            isSourceMode ||
            (effectiveSelection != null &&
                lineRange.intersectsClosed(
                  effectiveSelection.start,
                  effectiveSelection.end,
                ));
        if (prefixLen > 0) {
          final prefixRange = SourceRange(offset, offset + prefixLen);
          if (lineActive) {
            spans.add(
              ProjectedSpan(range: prefixRange, style: SpanStyle.syntaxMarker),
            );
          } else {
            concealed.add(prefixRange);
          }
        }
        if (offset + prefixLen < lineEnd) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(offset + prefixLen, lineEnd),
              style: SpanStyle.blockquote,
            ),
          );
        }
        offset = lineEnd + 1;
      }

    case BlockKind.callout:
      if (!isSourceMode && srcLen > 0) {
        lineFills.add(
          ProjectedLineFill(
            range: SourceRange(0, srcLen),
            kind: LineFillKind.calloutBar,
            calloutType: block.metadata.calloutType ?? 'note',
          ),
        );
      }
      final lines = src.split('\n');
      var offset = 0;
      for (var lineIdx = 0; lineIdx < lines.length; lineIdx++) {
        final line = lines[lineIdx];
        final lineEnd = offset + line.length;
        final lineRange = SourceRange(offset, lineEnd);
        final lineActive =
            isSourceMode ||
            (effectiveSelection != null &&
                lineRange.intersectsClosed(
                  effectiveSelection.start,
                  effectiveSelection.end,
                ));

        if (lineIdx == 0) {
          final qEnd = block.metadata.prefixEndUtf16.clamp(0, lineEnd);
          final hStart = block.metadata.calloutHeaderStartUtf16.clamp(
            qEnd,
            lineEnd,
          );
          final hEnd = block.metadata.calloutHeaderEndUtf16.clamp(
            hStart,
            lineEnd,
          );
          final tStart = block.metadata.calloutTitleStartUtf16.clamp(
            hEnd,
            lineEnd,
          );
          final tEnd = block.metadata.calloutTitleEndUtf16.clamp(
            tStart,
            lineEnd,
          );

          if (lineActive) {
            if (qEnd > 0) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(0, qEnd),
                  style: SpanStyle.syntaxMarker,
                ),
              );
            }
            if (hEnd > hStart) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(hStart, hEnd),
                  style: SpanStyle.calloutHeader,
                ),
              );
            }
          } else {
            final hideEnd = tEnd > tStart ? tStart : hEnd;
            if (hideEnd > 0) {
              concealed.add(SourceRange(0, hideEnd));
            }
          }
          if (tEnd > tStart) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(tStart, tEnd),
                style: SpanStyle.calloutTitle,
              ),
            );
          }
        } else {
          final (_, prefixLen) = MarkdownBlockParser.quotePrefixInfoForLine(
            line,
          );
          if (prefixLen > 0) {
            final prefixRange = SourceRange(offset, offset + prefixLen);
            if (lineActive) {
              spans.add(
                ProjectedSpan(
                  range: prefixRange,
                  style: SpanStyle.syntaxMarker,
                ),
              );
            } else {
              concealed.add(prefixRange);
            }
          }
        }
        offset = lineEnd + 1;
      }

    case BlockKind.codeFence:
    case BlockKind.mermaidBlock:
      if (!isSourceMode && srcLen > 0) {
        lineFills.add(
          ProjectedLineFill(
            range: SourceRange(0, srcLen),
            kind: LineFillKind.codeBlock,
          ),
        );
      }
      final firstNl = src.indexOf('\n');
      final lastNl = src.lastIndexOf('\n');
      final closed = block.metadata.fenceClosed;
      final concealFences =
          !isSourceMode && !isBlockActive && (closed || isReadingMode);

      if (firstNl == -1) {
        if (!concealFences && srcLen > 0) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(0, srcLen),
              style: SpanStyle.codeFenceMarker,
            ),
          );
        } else if (concealFences && srcLen > 0) {
          concealed.add(SourceRange(0, srcLen));
        }
      } else {
        final bodyStart = firstNl + 1;
        final bodyEnd = closed && lastNl >= firstNl ? lastNl : srcLen;
        if (concealFences) {
          concealed.add(SourceRange(0, bodyStart));
          if (closed && bodyEnd < srcLen) {
            concealed.add(SourceRange(bodyEnd, srcLen));
          }
        } else {
          if (firstNl > 0) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(0, firstNl),
                style: SpanStyle.codeFenceMarker,
              ),
            );
          }
          if (closed && lastNl + 1 < srcLen) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(lastNl + 1, srcLen),
                style: SpanStyle.codeFenceMarker,
              ),
            );
          }
        }
        if (bodyEnd > bodyStart) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(bodyStart, bodyEnd),
              style: SpanStyle.codeBlock,
            ),
          );
        }
      }

    case BlockKind.mathBlock:
      if (!isSourceMode && srcLen > 0) {
        lineFills.add(
          ProjectedLineFill(
            range: SourceRange(0, srcLen),
            kind: LineFillKind.mathBlock,
          ),
        );
      }
      final closed = block.metadata.fenceClosed;
      final concealMarkers =
          !isSourceMode && !isBlockActive && (closed || isReadingMode);
      final firstNl = src.indexOf('\n');
      final lastNl = src.lastIndexOf('\n');

      if (firstNl == -1) {
        // Single-line `$$...$$`.
        final bodyStart = 2.clamp(0, srcLen);
        final bodyEnd = closed ? (srcLen - 2).clamp(bodyStart, srcLen) : srcLen;
        if (concealMarkers) {
          if (bodyStart > 0) {
            concealed.add(SourceRange(0, bodyStart));
          }
          if (closed && bodyEnd < srcLen) {
            concealed.add(SourceRange(bodyEnd, srcLen));
          }
        } else {
          if (bodyStart > 0) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(0, bodyStart),
                style: SpanStyle.syntaxMarker,
              ),
            );
          }
          if (closed && bodyEnd < srcLen) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(bodyEnd, srcLen),
                style: SpanStyle.syntaxMarker,
              ),
            );
          }
        }
        if (bodyEnd > bodyStart) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(bodyStart, bodyEnd),
              style: SpanStyle.mathBlock,
            ),
          );
        }
      } else {
        // Multi-line `$$\n...\n$$`.
        final bodyStart = firstNl + 1;
        final bodyEnd = closed && lastNl >= firstNl ? lastNl : srcLen;
        if (concealMarkers) {
          concealed.add(SourceRange(0, bodyStart));
          if (closed && bodyEnd < srcLen) {
            concealed.add(SourceRange(bodyEnd, srcLen));
          }
        } else {
          if (firstNl > 0) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(0, firstNl),
                style: SpanStyle.syntaxMarker,
              ),
            );
          }
          if (closed && lastNl + 1 < srcLen) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(lastNl + 1, srcLen),
                style: SpanStyle.syntaxMarker,
              ),
            );
          }
        }
        if (bodyEnd > bodyStart) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(bodyStart, bodyEnd),
              style: SpanStyle.mathBlock,
            ),
          );
        }
      }

    case BlockKind.table:
      for (final hr in block.metadata.tableHeaderCellRanges) {
        if (!hr.isEmpty) {
          spans.add(ProjectedSpan(range: hr, style: SpanStyle.tableHeader));
        }
      }
      final delim = block.metadata.tableDelimiterRange;
      if (delim != null && !delim.isEmpty) {
        spans.add(ProjectedSpan(range: delim, style: SpanStyle.tableDelimiter));
      }

    case BlockKind.embedBlock:
      final openIdx = src.indexOf('![[');
      final closeIdx = src.lastIndexOf(']]');
      final target = block.metadata.embedTarget ?? src;
      final fullRange = SourceRange(0, srcLen);
      if (srcLen > 0) {
        links.add(
          ProjectedLink(
            range: fullRange,
            target: target,
            alias: block.metadata.embedAlias,
            kind: ProjectedLinkKind.embed,
          ),
        );
      }
      if (isSourceMode || isBlockActive) {
        if (openIdx >= 0 && closeIdx > openIdx + 3) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(openIdx, openIdx + 3),
              style: SpanStyle.syntaxMarker,
            ),
          );
          final pipe = block.metadata.embedPipeRange;
          if (pipe != null) {
            if (pipe.start > openIdx + 3) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(openIdx + 3, pipe.start),
                  style: SpanStyle.embedRaw,
                ),
              );
            }
            spans.add(
              ProjectedSpan(range: pipe, style: SpanStyle.syntaxMarker),
            );
            if (closeIdx > pipe.end) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(pipe.end, closeIdx),
                  style: SpanStyle.embed,
                ),
              );
            }
          } else {
            spans.add(
              ProjectedSpan(
                range: SourceRange(openIdx + 3, closeIdx),
                style: SpanStyle.embedRaw,
              ),
            );
          }
          spans.add(
            ProjectedSpan(
              range: SourceRange(closeIdx, closeIdx + 2),
              style: SpanStyle.syntaxMarker,
            ),
          );
        }
      } else if (srcLen > 0) {
        spans.add(ProjectedSpan(range: fullRange, style: SpanStyle.embed));
      }

    case BlockKind.thematicBreak:
      if ((isSourceMode || isBlockActive) && srcLen > 0) {
        spans.add(
          ProjectedSpan(
            range: SourceRange(0, srcLen),
            style: SpanStyle.syntaxMarker,
          ),
        );
      }

    case BlockKind.paragraph:
      break;
  }

  // Inline AST projections.
  _projectInlineList(
    block.inlineNodes,
    effectiveSelection,
    isSourceMode,
    spans,
    concealed,
    replacements,
    strikes,
    links,
  );

  // Normalize, deduplicate, and sort per schema v1 parity contract.
  final normConcealed = _dedupeRanges(concealed);
  final normReplacements = _dedupeReplacements(replacements);
  final normSpans = _dedupeSpans(spans);
  final normStrikes = _dedupeRanges(strikes);
  final normLineFills = _dedupeLineFills(lineFills);
  final normLinks = _dedupeLinks(links);

  return BlockProjection(
    kind: block.kind,
    active: isBlockActive,
    spans: normSpans,
    concealed: normConcealed,
    replacements: normReplacements,
    lineFills: normLineFills,
    strikes: normStrikes,
    links: normLinks,
    widgetKind: widgetKind,
  );
}

void _projectInlineList(
  List<InlineNode> nodes,
  SourceRange? activeSelection,
  bool isSourceMode,
  List<ProjectedSpan> spans,
  List<SourceRange> concealed,
  List<ProjectedReplacement> replacements,
  List<SourceRange> strikes,
  List<ProjectedLink> links,
) {
  for (final node in nodes) {
    final expanded =
        isSourceMode ||
        (activeSelection != null &&
            node.range.intersectsClosed(
              activeSelection.start,
              activeSelection.end,
            ));

    switch (node.kind) {
      case InlineKind.bold:
      case InlineKind.italic:
      case InlineKind.strikethrough:
      case InlineKind.highlight:
      case InlineKind.inlineCode:
      case InlineKind.mathInline:
        final style = switch (node.kind) {
          InlineKind.bold => SpanStyle.bold,
          InlineKind.italic => SpanStyle.italic,
          InlineKind.strikethrough => SpanStyle.strikethrough,
          InlineKind.highlight => SpanStyle.highlight,
          InlineKind.inlineCode => SpanStyle.inlineCode,
          InlineKind.mathInline => SpanStyle.inlineMath,
          _ => SpanStyle.bold,
        };
        if (!node.contentRange.isEmpty) {
          spans.add(ProjectedSpan(range: node.contentRange, style: style));
          if (node.kind == InlineKind.strikethrough) {
            strikes.add(node.contentRange);
          }
        }
        final openRange = SourceRange(
          node.range.start,
          node.contentRange.start,
        );
        final closeRange = SourceRange(node.contentRange.end, node.range.end);
        if (expanded) {
          if (!openRange.isEmpty) {
            spans.add(
              ProjectedSpan(range: openRange, style: SpanStyle.syntaxMarker),
            );
          }
          if (!closeRange.isEmpty) {
            spans.add(
              ProjectedSpan(range: closeRange, style: SpanStyle.syntaxMarker),
            );
          }
        } else {
          if (!openRange.isEmpty) {
            concealed.add(openRange);
          }
          if (!closeRange.isEmpty) {
            concealed.add(closeRange);
          }
        }

      case InlineKind.wikilink:
        final target = node.target ?? '';
        final openEnd = node.range.start + 2;
        final closeStart = node.range.end - 2;
        final hasAlias = node.alias != null && node.pipeRange != null;
        if (hasAlias) {
          links.add(
            ProjectedLink(
              range: node.range,
              target: target,
              alias: node.alias,
              kind: ProjectedLinkKind.wikilink,
            ),
          );
          if (expanded) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(node.range.start, openEnd),
                style: SpanStyle.syntaxMarker,
              ),
            );
            if (node.pipeRange!.start > openEnd) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(openEnd, node.pipeRange!.start),
                  style: SpanStyle.wikilinkRaw,
                ),
              );
            }
            spans.add(
              ProjectedSpan(
                range: node.pipeRange!,
                style: SpanStyle.syntaxMarker,
              ),
            );
            if (closeStart > node.pipeRange!.end) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(node.pipeRange!.end, closeStart),
                  style: SpanStyle.wikilink,
                ),
              );
            }
            spans.add(
              ProjectedSpan(
                range: SourceRange(closeStart, node.range.end),
                style: SpanStyle.syntaxMarker,
              ),
            );
          } else {
            replacements.add(
              ProjectedReplacement(
                range: node.range,
                displayText: node.alias!,
                kind: ReplacementKind.wikilinkAlias,
                style: SpanStyle.wikilink,
              ),
            );
            spans.add(
              ProjectedSpan(range: node.range, style: SpanStyle.wikilink),
            );
          }
        } else {
          links.add(
            ProjectedLink(
              range: expanded ? node.range : node.contentRange,
              target: target,
              kind: ProjectedLinkKind.wikilink,
            ),
          );
          if (expanded) {
            spans.add(
              ProjectedSpan(
                range: SourceRange(node.range.start, openEnd),
                style: SpanStyle.syntaxMarker,
              ),
            );
            spans.add(
              ProjectedSpan(
                range: node.contentRange,
                style: SpanStyle.wikilinkRaw,
              ),
            );
            spans.add(
              ProjectedSpan(
                range: SourceRange(closeStart, node.range.end),
                style: SpanStyle.syntaxMarker,
              ),
            );
          } else {
            concealed.add(SourceRange(node.range.start, openEnd));
            concealed.add(SourceRange(closeStart, node.range.end));
            spans.add(
              ProjectedSpan(
                range: node.contentRange,
                style: SpanStyle.wikilink,
              ),
            );
          }
        }

      case InlineKind.embed:
        final target = node.target ?? '';
        final openEnd = node.range.start + 3;
        final closeStart = node.range.end - 2;
        links.add(
          ProjectedLink(
            range: node.range,
            target: target,
            alias: node.alias,
            kind: ProjectedLinkKind.embed,
          ),
        );
        if (expanded) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(node.range.start, openEnd),
              style: SpanStyle.syntaxMarker,
            ),
          );
          if (node.pipeRange != null) {
            if (node.pipeRange!.start > openEnd) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(openEnd, node.pipeRange!.start),
                  style: SpanStyle.embedRaw,
                ),
              );
            }
            spans.add(
              ProjectedSpan(
                range: node.pipeRange!,
                style: SpanStyle.syntaxMarker,
              ),
            );
            if (closeStart > node.pipeRange!.end) {
              spans.add(
                ProjectedSpan(
                  range: SourceRange(node.pipeRange!.end, closeStart),
                  style: SpanStyle.embed,
                ),
              );
            }
          } else {
            spans.add(
              ProjectedSpan(
                range: SourceRange(openEnd, closeStart),
                style: SpanStyle.embedRaw,
              ),
            );
          }
          spans.add(
            ProjectedSpan(
              range: SourceRange(closeStart, node.range.end),
              style: SpanStyle.syntaxMarker,
            ),
          );
        } else {
          final label = node.alias ?? target;
          replacements.add(
            ProjectedReplacement(
              range: node.range,
              displayText: label,
              kind: node.isImageEmbed
                  ? ReplacementKind.embedImage
                  : ReplacementKind.embedNote,
              style: SpanStyle.embed,
            ),
          );
          spans.add(ProjectedSpan(range: node.range, style: SpanStyle.embed));
        }

      case InlineKind.link:
        final target = node.target ?? '';
        links.add(
          ProjectedLink(
            range: expanded ? node.range : node.contentRange,
            target: target,
            kind: ProjectedLinkKind.external,
          ),
        );
        if (expanded) {
          spans.add(
            ProjectedSpan(
              range: SourceRange(node.range.start, node.contentRange.start),
              style: SpanStyle.syntaxMarker,
            ),
          );
          spans.add(
            ProjectedSpan(range: node.contentRange, style: SpanStyle.link),
          );
          spans.add(
            ProjectedSpan(
              range: SourceRange(node.contentRange.end, node.range.end),
              style: SpanStyle.syntaxMarker,
            ),
          );
        } else {
          concealed.add(SourceRange(node.range.start, node.contentRange.start));
          concealed.add(SourceRange(node.contentRange.end, node.range.end));
          spans.add(
            ProjectedSpan(range: node.contentRange, style: SpanStyle.link),
          );
        }

      case InlineKind.bareUrl:
        final target = node.target ?? '';
        spans.add(ProjectedSpan(range: node.range, style: SpanStyle.link));
        links.add(
          ProjectedLink(
            range: node.range,
            target: target,
            kind: ProjectedLinkKind.external,
          ),
        );

      case InlineKind.tag:
        spans.add(ProjectedSpan(range: node.range, style: SpanStyle.tag));
        links.add(
          ProjectedLink(
            range: node.range,
            target: node.target ?? '',
            kind: ProjectedLinkKind.tag,
          ),
        );

      case InlineKind.escape:
        final slashRange = SourceRange(node.range.start, node.range.start + 1);
        if (expanded) {
          spans.add(
            ProjectedSpan(range: slashRange, style: SpanStyle.syntaxMarker),
          );
        } else {
          concealed.add(slashRange);
        }
    }

    if (node.children.isNotEmpty) {
      _projectInlineList(
        node.children,
        activeSelection,
        isSourceMode,
        spans,
        concealed,
        replacements,
        strikes,
        links,
      );
    }
  }
}

List<SourceRange> _dedupeRanges(List<SourceRange> input) {
  final filtered = input.where((r) => !r.isEmpty).toList()
    ..sort((a, b) {
      final c = a.start.compareTo(b.start);
      return c != 0 ? c : a.end.compareTo(b.end);
    });
  final out = <SourceRange>[];
  for (final r in filtered) {
    if (out.isEmpty || out.last != r) {
      out.add(r);
    }
  }
  return out;
}

List<ProjectedReplacement> _dedupeReplacements(
  List<ProjectedReplacement> input,
) {
  final sorted = List<ProjectedReplacement>.of(input)
    ..sort((a, b) {
      final c = a.range.start.compareTo(b.range.start);
      return c != 0 ? c : a.range.end.compareTo(b.range.end);
    });
  final out = <ProjectedReplacement>[];
  for (final r in sorted) {
    if (out.isEmpty || out.last != r) {
      out.add(r);
    }
  }
  return out;
}

List<ProjectedSpan> _dedupeSpans(List<ProjectedSpan> input) {
  final sorted = input.where((s) => !s.range.isEmpty).toList()
    ..sort((a, b) {
      var c = a.range.start.compareTo(b.range.start);
      if (c != 0) {
        return c;
      }
      c = a.range.end.compareTo(b.range.end);
      if (c != 0) {
        return c;
      }
      return a.style.wireName.compareTo(b.style.wireName);
    });
  final out = <ProjectedSpan>[];
  for (final s in sorted) {
    if (out.isEmpty || out.last != s) {
      out.add(s);
    }
  }
  return out;
}

List<ProjectedLineFill> _dedupeLineFills(List<ProjectedLineFill> input) {
  final sorted = List<ProjectedLineFill>.of(input)
    ..sort((a, b) {
      var c = a.range.start.compareTo(b.range.start);
      if (c != 0) {
        return c;
      }
      c = a.range.end.compareTo(b.range.end);
      if (c != 0) {
        return c;
      }
      return a.kind.wireName.compareTo(b.kind.wireName);
    });
  final out = <ProjectedLineFill>[];
  for (final f in sorted) {
    if (out.isEmpty || out.last != f) {
      out.add(f);
    }
  }
  return out;
}

List<ProjectedLink> _dedupeLinks(List<ProjectedLink> input) {
  final sorted = List<ProjectedLink>.of(input)
    ..sort((a, b) {
      var c = a.range.start.compareTo(b.range.start);
      if (c != 0) {
        return c;
      }
      c = a.range.end.compareTo(b.range.end);
      if (c != 0) {
        return c;
      }
      c = a.kind.wireName.compareTo(b.kind.wireName);
      if (c != 0) {
        return c;
      }
      return a.target.compareTo(b.target);
    });
  final out = <ProjectedLink>[];
  for (final l in sorted) {
    if (out.isEmpty || out.last != l) {
      out.add(l);
    }
  }
  return out;
}

WidgetBlockKind _resolveWidgetKind(
  BlockNode block,
  bool isBlockActive,
  ViewMode mode,
) {
  if (mode == ViewMode.source) {
    return WidgetBlockKind.text;
  }
  return switch (block.kind) {
    BlockKind.table => WidgetBlockKind.table,
    BlockKind.callout => WidgetBlockKind.callout,
    BlockKind.embedBlock =>
      isBlockActive
          ? WidgetBlockKind.text
          : (block.metadata.isImageEmbed
                ? WidgetBlockKind.embedImage
                : WidgetBlockKind.embedNote),
    BlockKind.mathBlock =>
      (!isBlockActive &&
              (block.metadata.fenceClosed || mode == ViewMode.reading))
          ? WidgetBlockKind.mathBlock
          : WidgetBlockKind.text,
    BlockKind.mermaidBlock =>
      (!isBlockActive &&
              (block.metadata.fenceClosed || mode == ViewMode.reading))
          ? WidgetBlockKind.mermaidBlock
          : WidgetBlockKind.text,
    BlockKind.thematicBreak =>
      isBlockActive ? WidgetBlockKind.text : WidgetBlockKind.thematicBreak,
    _ => WidgetBlockKind.text,
  };
}

SpanStyle _headingStyleForLevel(int level) {
  return switch (level) {
    1 => SpanStyle.heading1,
    2 => SpanStyle.heading2,
    3 => SpanStyle.heading3,
    4 => SpanStyle.heading4,
    5 => SpanStyle.heading5,
    _ => SpanStyle.heading6,
  };
}

@immutable
class _OffsetSegment {
  const _OffsetSegment({
    required this.srcStart,
    required this.srcEnd,
    required this.dispStart,
    required this.dispEnd,
    required this.isAtomicReplacement,
  });

  final int srcStart;
  final int srcEnd;
  final int dispStart;
  final int dispEnd;
  final bool isAtomicReplacement;
}

/// Bijective offset mapper between raw Markdown UTF-16 offsets and rendered
/// `RichText` display UTF-16 offsets.
class OffsetMap {
  OffsetMap._(
    this._segments, {
    required this.sourceLength,
    required this.displayLength,
  });

  final int sourceLength;
  final int displayLength;
  final List<_OffsetSegment> _segments;

  int sourceToDisplay(int srcOffset) {
    final clamped = srcOffset.clamp(0, sourceLength);
    for (final seg in _segments) {
      if (clamped < seg.srcStart) {
        return seg.dispStart;
      }
      if (clamped <= seg.srcEnd) {
        if (seg.dispStart == seg.dispEnd) {
          return seg.dispStart;
        }
        if (seg.isAtomicReplacement) {
          return clamped == seg.srcEnd ? seg.dispEnd : seg.dispStart;
        }
        return seg.dispStart + (clamped - seg.srcStart);
      }
    }
    return displayLength;
  }

  int displayToSource(int dispOffset) {
    final clamped = dispOffset.clamp(0, displayLength);
    for (final seg in _segments) {
      if (seg.dispStart == seg.dispEnd) {
        continue;
      }
      if (clamped < seg.dispStart) {
        return seg.srcStart;
      }
      if (clamped <= seg.dispEnd) {
        if (seg.isAtomicReplacement) {
          final mid = (seg.dispStart + seg.dispEnd) / 2.0;
          return clamped >= mid ? seg.srcEnd : seg.srcStart;
        }
        return seg.srcStart + (clamped - seg.dispStart);
      }
    }
    return sourceLength;
  }

  TextRange sourceRangeToDisplay(int srcStart, int srcEnd) {
    final a = sourceToDisplay(srcStart);
    final b = sourceToDisplay(srcEnd);
    return a <= b ? TextRange(start: a, end: b) : TextRange(start: b, end: a);
  }
}

/// Complete Flutter display representation built from [BlockNode] + [BlockProjection].
class DisplayProjection {
  const DisplayProjection({
    required this.displayText,
    required this.textSpan,
    required this.offsetMap,
    required this.projection,
  });

  final String displayText;
  final TextSpan textSpan;
  final OffsetMap offsetMap;
  final BlockProjection projection;

  /// Keep already resolved links, styled runs and offset segments when only
  /// the last plain run changes. The parser still decides *all* formatting.
  /// Touching a marker or moving a conceal boundary uses the full builder.
  DisplayProjection? editPlainTail(
    String before,
    String after,
    BlockProjection next,
  ) {
    final runs = textSpan.children;
    final segments = offsetMap._segments;
    if (next.kind != BlockKind.paragraph ||
        projection.kind != next.kind ||
        runs == null ||
        runs.isEmpty ||
        segments.isEmpty ||
        runs.last is! TextSpan) {
      return null;
    }
    final last = runs.last as TextSpan;
    final old = last.text;
    final segment = segments.last;
    if (old == null ||
        old.isEmpty ||
        !identical(last.style, textSpan.style) ||
        segment.isAtomicReplacement ||
        segment.dispEnd == segment.dispStart ||
        segment.srcEnd != before.length ||
        !before.endsWith(old)) {
      return null;
    }
    final start = before.length - old.length;
    if (start < segment.srcStart ||
        after.length <= start ||
        !after.startsWith(before.substring(0, start)) ||
        !listEquals(next.spans, projection.spans) ||
        !listEquals(next.concealed, projection.concealed) ||
        !listEquals(next.replacements, projection.replacements) ||
        !listEquals(next.strikes, projection.strikes)) {
      return null;
    }
    final tail = after.substring(start);
    final text =
        displayText.substring(0, displayText.length - old.length) + tail;
    final updatedRuns = List.of(runs, growable: false);
    updatedRuns.last = TextSpan(text: tail, style: last.style);
    final updatedSegments = List.of(segments, growable: false);
    updatedSegments.last = _OffsetSegment(
      srcStart: segment.srcStart,
      srcEnd: after.length,
      dispStart: segment.dispStart,
      dispEnd: text.length,
      isAtomicReplacement: false,
    );
    return DisplayProjection(
      displayText: text,
      textSpan: TextSpan(style: textSpan.style, children: updatedRuns),
      offsetMap: OffsetMap._(
        updatedSegments,
        sourceLength: after.length,
        displayLength: text.length,
      ),
      projection: next,
    );
  }
}

/// Builds a styled Flutter [DisplayProjection] + [OffsetMap] from a [BlockNode]
/// and its [BlockProjection], including optional IME [composingRange] underline.
DisplayProjection buildDisplayProjection({
  required BlockNode block,
  required BlockProjection projection,
  required PigcodeColors colors,
  TextRange? composingRange,
  bool omitTaskMarkerReplacement = false,
}) {
  final source = block.source;
  final srcLen = source.length;
  if (projection.replacements.isEmpty &&
      projection.concealed.isEmpty &&
      projection.spans.isEmpty &&
      projection.strikes.isEmpty &&
      (composingRange == null ||
          composingRange.isCollapsed ||
          !composingRange.isValid)) {
    return DisplayProjection(
      displayText: source,
      textSpan: TextSpan(style: _baseTextStyle(colors), text: source),
      offsetMap: OffsetMap._(
        [
          _OffsetSegment(
            srcStart: 0,
            srcEnd: srcLen,
            dispStart: 0,
            dispEnd: srcLen,
            isAtomicReplacement: false,
          ),
        ],
        sourceLength: srcLen,
        displayLength: srcLen,
      ),
      projection: projection,
    );
  }
  final mutations = <_DisplayMutation>[];
  for (final r in projection.replacements) {
    if (r.range.start < srcLen && r.range.end > r.range.start) {
      final isLeadingTaskReplacement =
          omitTaskMarkerReplacement &&
          block.isTaskItem &&
          (r.kind == ReplacementKind.taskUnchecked ||
              r.kind == ReplacementKind.taskChecked);
      final endWithSpace =
          isLeadingTaskReplacement &&
              r.range.end < srcLen &&
              source.codeUnitAt(r.range.end) == 0x20
          ? r.range.end + 1
          : r.range.end;
      mutations.add(
        _DisplayMutation(
          start: r.range.start.clamp(0, srcLen),
          end: endWithSpace.clamp(0, srcLen),
          replacement: isLeadingTaskReplacement ? '' : r.displayText,
          style: r.style,
        ),
      );
    }
  }
  for (final c in projection.concealed) {
    final s = c.start.clamp(0, srcLen);
    final e = c.end.clamp(s, srcLen);
    if (e <= s) {
      continue;
    }
    final overlapsReplacement = mutations.any((m) => m.start < e && s < m.end);
    if (!overlapsReplacement) {
      mutations.add(_DisplayMutation(start: s, end: e, replacement: ''));
    }
  }
  mutations.sort((a, b) => a.start.compareTo(b.start));

  final cleanMutations = <_DisplayMutation>[];
  var cursor = 0;
  for (final m in mutations) {
    if (m.start < cursor) {
      continue;
    }
    cleanMutations.add(m);
    cursor = m.end;
  }

  final segments = <_OffsetSegment>[];
  final children = <InlineSpan>[];
  final displayBuf = StringBuffer();
  var srcPos = 0;
  var dispPos = 0;

  void appendVisibleSourceSlice(int sliceStart, int sliceEnd) {
    if (sliceEnd <= sliceStart) {
      return;
    }
    segments.add(
      _OffsetSegment(
        srcStart: sliceStart,
        srcEnd: sliceEnd,
        dispStart: dispPos,
        dispEnd: dispPos + (sliceEnd - sliceStart),
        isAtomicReplacement: false,
      ),
    );
    displayBuf.write(source.substring(sliceStart, sliceEnd));
    dispPos += sliceEnd - sliceStart;

    final cuts = <int>{sliceStart, sliceEnd};
    for (final sp in projection.spans) {
      if (sp.range.end > sliceStart && sp.range.start < sliceEnd) {
        cuts.add(sp.range.start.clamp(sliceStart, sliceEnd));
        cuts.add(sp.range.end.clamp(sliceStart, sliceEnd));
      }
    }
    for (final st in projection.strikes) {
      if (st.end > sliceStart && st.start < sliceEnd) {
        cuts.add(st.start.clamp(sliceStart, sliceEnd));
        cuts.add(st.end.clamp(sliceStart, sliceEnd));
      }
    }
    if (composingRange != null &&
        composingRange.isValid &&
        !composingRange.isCollapsed) {
      final cs = composingRange.start.clamp(0, srcLen);
      final ce = composingRange.end.clamp(cs, srcLen);
      if (ce > sliceStart && cs < sliceEnd) {
        cuts.add(cs.clamp(sliceStart, sliceEnd));
        cuts.add(ce.clamp(sliceStart, sliceEnd));
      }
    }

    final sortedCuts = cuts.toList()..sort();
    for (var i = 0; i + 1 < sortedCuts.length; i++) {
      final a = sortedCuts[i];
      final b = sortedCuts[i + 1];
      if (b <= a) {
        continue;
      }
      final style = _composeTextStyle(
        a: a,
        b: b,
        projection: projection,
        colors: colors,
        composingRange: composingRange,
      );
      children.add(TextSpan(text: source.substring(a, b), style: style));
    }
  }

  for (final m in cleanMutations) {
    if (m.start > srcPos) {
      appendVisibleSourceSlice(srcPos, m.start);
    }
    if (m.replacement.isEmpty) {
      segments.add(
        _OffsetSegment(
          srcStart: m.start,
          srcEnd: m.end,
          dispStart: dispPos,
          dispEnd: dispPos,
          isAtomicReplacement: false,
        ),
      );
    } else {
      final rLen = m.replacement.length;
      segments.add(
        _OffsetSegment(
          srcStart: m.start,
          srcEnd: m.end,
          dispStart: dispPos,
          dispEnd: dispPos + rLen,
          isAtomicReplacement: true,
        ),
      );
      displayBuf.write(m.replacement);
      dispPos += rLen;
      children.add(
        TextSpan(
          text: m.replacement,
          style: _styleForSpanStyle(
            base: _baseTextStyle(colors),
            style: m.style ?? SpanStyle.wikilink,
            colors: colors,
          ),
        ),
      );
    }
    srcPos = m.end;
  }

  if (srcPos < srcLen) {
    appendVisibleSourceSlice(srcPos, srcLen);
  }

  final baseStyle = _baseTextStyle(colors);
  return DisplayProjection(
    displayText: displayBuf.toString(),
    textSpan: TextSpan(
      style: baseStyle,
      children: children.isEmpty
          ? const <InlineSpan>[TextSpan(text: '')]
          : children,
    ),
    offsetMap: OffsetMap._(
      segments,
      sourceLength: srcLen,
      displayLength: dispPos,
    ),
    projection: projection,
  );
}

class _DisplayMutation {
  const _DisplayMutation({
    required this.start,
    required this.end,
    required this.replacement,
    this.style,
  });

  final int start;
  final int end;
  final String replacement;
  final SpanStyle? style;
}

final _defaultStyles = Expando<TextStyle>();
TextStyle _baseTextStyle(PigcodeColors colors) {
  return _defaultStyles[colors] ??= TextStyle(
    fontSize: 16,
    height: 1.625,
    fontWeight: FontWeight.w400,
    color: colors.textBody,
  );
}

TextStyle _composeTextStyle({
  required int a,
  required int b,
  required BlockProjection projection,
  required PigcodeColors colors,
  required TextRange? composingRange,
}) {
  var style = _baseTextStyle(colors);
  final decorations = <TextDecoration>[];

  for (final sp in projection.spans) {
    if (sp.range.start <= a && sp.range.end >= b) {
      style = _styleForSpanStyle(base: style, style: sp.style, colors: colors);
      if (sp.style == SpanStyle.wikilink || sp.style == SpanStyle.link) {
        decorations.add(TextDecoration.underline);
      }
      if (sp.style == SpanStyle.taskDone) {
        decorations.add(TextDecoration.lineThrough);
      }
    }
  }
  for (final st in projection.strikes) {
    if (st.start <= a && st.end >= b) {
      decorations.add(TextDecoration.lineThrough);
    }
  }
  if (composingRange != null &&
      composingRange.isValid &&
      !composingRange.isCollapsed &&
      composingRange.start <= a &&
      composingRange.end >= b) {
    decorations.add(TextDecoration.underline);
    style = style.copyWith(
      decorationStyle: TextDecorationStyle.solid,
      decorationColor: colors.textPrimary,
      backgroundColor: colors.selected,
    );
  }

  if (decorations.isNotEmpty) {
    style = style.copyWith(decoration: TextDecoration.combine(decorations));
  }
  return style;
}

TextStyle _styleForSpanStyle({
  required TextStyle base,
  required SpanStyle style,
  required PigcodeColors colors,
}) {
  return switch (style) {
    SpanStyle.heading1 => base.copyWith(
      fontSize: 24,
      height: 1.32,
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
      letterSpacing: -0.3,
    ),
    SpanStyle.heading2 => base.copyWith(
      fontSize: 20,
      height: 1.35,
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
      letterSpacing: -0.2,
    ),
    SpanStyle.heading3 => base.copyWith(
      fontSize: 17.5,
      height: 1.4,
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
    ),
    SpanStyle.heading4 => base.copyWith(
      fontSize: 16,
      height: 1.45,
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
    ),
    SpanStyle.heading5 => base.copyWith(
      fontSize: 15,
      height: 1.5,
      fontWeight: FontWeight.w600,
      color: colors.textSecondary,
    ),
    SpanStyle.heading6 => base.copyWith(
      fontSize: 14,
      height: 1.5,
      fontWeight: FontWeight.w600,
      color: colors.textMuted,
    ),
    SpanStyle.bold => base.copyWith(
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
    ),
    SpanStyle.italic => base.copyWith(fontStyle: FontStyle.italic),
    SpanStyle.strikethrough => base.copyWith(color: colors.textMuted),
    SpanStyle.highlight => base.copyWith(
      backgroundColor: colors.warningTint,
      color: colors.textPrimary,
    ),
    SpanStyle.inlineCode => base.copyWith(
      fontFamily: 'monospace',
      fontSize: (base.fontSize ?? 15) * 0.88,
      backgroundColor: colors.codeInset,
      color: colors.textPrimary,
    ),
    SpanStyle.inlineMath || SpanStyle.mathBlock => base.copyWith(
      fontFamily: 'monospace',
      color: colors.textPrimary,
      backgroundColor: colors.codeInset,
    ),
    SpanStyle.wikilink => base.copyWith(
      color: colors.textPrimary,
      fontWeight: FontWeight.w500,
      decorationColor: colors.controlBorder,
    ),
    SpanStyle.wikilinkRaw => base.copyWith(
      color: colors.textSecondary,
      backgroundColor: colors.field,
      fontFamily: 'monospace',
      fontSize: (base.fontSize ?? 15) * 0.92,
    ),
    SpanStyle.link => base.copyWith(
      color: colors.textPrimary,
      decorationColor: colors.controlBorder,
    ),
    SpanStyle.embed => base.copyWith(
      color: colors.textSecondary,
      backgroundColor: colors.field,
      fontWeight: FontWeight.w500,
    ),
    SpanStyle.embedRaw => base.copyWith(
      color: colors.textMuted,
      backgroundColor: colors.field,
      fontFamily: 'monospace',
      fontSize: (base.fontSize ?? 15) * 0.9,
    ),
    SpanStyle.tag => base.copyWith(
      color: colors.textSecondary,
      backgroundColor: colors.field,
      fontSize: (base.fontSize ?? 15) * 0.9,
      fontWeight: FontWeight.w500,
    ),
    SpanStyle.syntaxMarker ||
    SpanStyle.codeFenceMarker ||
    SpanStyle.listMarker ||
    SpanStyle.taskCheckbox ||
    SpanStyle.tableDelimiter => base.copyWith(
      color: colors.textMuted,
      fontWeight: FontWeight.w400,
    ),
    SpanStyle.codeBlock => base.copyWith(
      fontFamily: 'monospace',
      fontSize: 13,
      height: 1.5,
      color: colors.textPrimary,
    ),
    SpanStyle.blockquote => base.copyWith(color: colors.textSecondary),
    SpanStyle.calloutHeader => base.copyWith(
      fontFamily: 'monospace',
      color: colors.textSecondary,
      fontWeight: FontWeight.w600,
    ),
    SpanStyle.calloutTitle || SpanStyle.tableHeader => base.copyWith(
      fontWeight: FontWeight.w600,
      color: colors.textPrimary,
    ),
    SpanStyle.taskDone => base.copyWith(color: colors.textMuted),
  };
}
