import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../core/image_attachment_picker.dart';
import '../../state/providers.dart';
import '../kb_poc/block_layout_registry.dart';
import '../kb_poc/block_renderers.dart';
import '../kb_poc/block_sliver.dart';
import '../kb_poc/completion_overlay.dart';
import '../kb_poc/delta_input_bridge.dart';
import '../kb_poc/document_model.dart';
import '../kb_poc/editor_controller.dart';
import '../kb_poc/history_buttons.dart';
import '../kb_poc/projection.dart';
import '../kb_poc/selection_overlay_controller.dart';
import '../thread/thread_page.dart';
import 'kb_browser_pane.dart';
import 'kb_editor_viewport.dart';
import 'kb_frontmatter_editor.dart';
import 'kb_note_find.dart';
import 'kb_review_page.dart';
import 'kb_sheets.dart';
import 'kb_sync_center.dart';
import 'kb_template_sheet.dart';

/// Markdown 文件路径相对当前笔记解析，禁止越过知识库根目录。
String? kbMarkdownDestination(String source, String raw) {
  String path;
  try {
    // Uri.decodeComponent requires ASCII input. Preserve literal Unicode
    // alongside already escaped UTF-8 without applying a second decode.
    final encoded = raw.trim().replaceAllMapped(
      RegExp(r'[^\x00-\x7f]+'),
      (match) => Uri.encodeComponent(match[0]!),
    );
    path = Uri.decodeComponent(encoded);
  } on ArgumentError {
    return null;
  } on FormatException {
    return null;
  }
  if (path.isEmpty ||
      path.startsWith('//') ||
      path.contains('\\') ||
      path.contains('\x00') ||
      path.endsWith('/')) {
    return null;
  }
  final parts = path.startsWith('/')
      ? <String>[]
      : (source.split('/')..removeLast());
  for (final segment in path.split('/')) {
    if (segment.isEmpty || segment == '.') continue;
    if (segment == '..') {
      if (parts.isEmpty) return null;
      parts.removeLast();
    } else {
      parts.add(segment);
    }
  }
  if (parts.isEmpty ||
      path.split('/').last == '..' ||
      path.split('/').last == '.') {
    return null;
  }
  final file = parts.join('/');
  if (file.toLowerCase().endsWith('.md')) return file;
  return parts.last.contains('.') ? null : '$file.md';
}

/// Match a complete heading or explicit paragraph id, never a partial title.
int? kbAnchorBlockIndex(List<BlockNode> blocks, String anchor) {
  final needle = anchor.trim().replaceFirst(RegExp(r'^#'), '').trim();
  if (needle.isEmpty) return null;
  final heading = RegExp(r'^\s*#{1,6}\s+');
  final blockId = RegExp(r'\s+\^\S+$');
  for (var i = 0; i < blocks.length; i++) {
    final block = blocks[i];
    if (needle.startsWith('^')) {
      if (block.kind != BlockKind.codeFence &&
          block.kind != BlockKind.mermaidBlock &&
          block.source.trimRight().split(RegExp(r'\s+')).last == needle) {
        return i;
      }
    } else if (block.kind == BlockKind.heading) {
      final title = block.source
          .replaceFirst(heading, '')
          .replaceFirst(blockId, '')
          .trim()
          .toLowerCase();
      if (title == needle.toLowerCase() ||
          title.replaceAll(' ', '-') == needle.toLowerCase()) {
        return i;
      }
    }
  }
  return null;
}

/// Dedicated full-screen immersive note editor route pushed on compact/phone
/// screens so the top KB switcher header and bottom navigation bar
/// stay completely out of the reading & writing canvas.
class KbNoteEditorPage extends ConsumerWidget {
  const KbNoteEditorPage({
    super.key,
    this.autofocusInlineTitle = false,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final bool autofocusInlineTitle;
  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = PigcodeColors.of(context);
    final notifier = ref.read(kbProvider.notifier);

    ref.listen<KbState>(kbProvider, (prev, next) {
      if (next.statusMessage != null &&
          next.statusMessage != prev?.statusMessage) {
        final msg = next.statusMessage!;
        ScaffoldMessenger.of(context)
          ..hideCurrentSnackBar()
          ..showSnackBar(
            SnackBar(
              content: Text(msg),
              behavior: SnackBarBehavior.floating,
              duration: const Duration(seconds: 2),
              margin: const EdgeInsets.fromLTRB(16, 0, 16, 56),
            ),
          );
        Future<void>.microtask(notifier.clearStatusMessage);
      }
    });

    return Scaffold(
      key: const ValueKey<String>('kb-note-editor-page'),
      backgroundColor: colors.canvas,
      resizeToAvoidBottomInset: true,
      body: KbEditorView(
        showBackToBrowser: true,
        includeTopSafeArea: true,
        autofocusInlineTitle: autofocusInlineTitle,
        onBackToBrowser: () => Navigator.of(context).maybePop(),
        onNavigateToHosts: onNavigateToHosts == null
            ? null
            : () {
                Navigator.of(context).maybePop();
                onNavigateToHosts!();
              },
        onNavigateToThreads: onNavigateToThreads == null
            ? null
            : () {
                Navigator.of(context).maybePop();
                onNavigateToThreads!();
              },
      ),
    );
  }
}

/// Quiet Obsidian-style Mobile pure-Dart Live Preview editor reusing the Gate 0
/// single `DeltaTextInputClient` + `SliverList` + `SelectionOverlay` engine,
/// wired to live `kb.*` RPCs, Editable Inline Title, iOS scroll-fade nav bar,
/// chunked image embeds, and conflict resolution.
class KbEditorView extends ConsumerStatefulWidget {
  const KbEditorView({
    super.key,
    this.onBackToBrowser,
    this.showBackToBrowser = false,
    this.includeTopSafeArea = false,
    this.autofocusInlineTitle = false,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final VoidCallback? onBackToBrowser;
  final bool showBackToBrowser;
  final bool includeTopSafeArea;
  final bool autofocusInlineTitle;
  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  ConsumerState<KbEditorView> createState() => _KbEditorViewState();
}

class _KbEditorViewState extends ConsumerState<KbEditorView>
    with WidgetsBindingObserver {
  late final KbEditorController _controller;
  late final _find = KbNoteFind(_refreshFind);
  final _composing = ValueNotifier(false);
  final _choiceHint = ValueNotifier(false);
  late final KbDeltaInputBridge _inputBridge;
  late final BlockLayoutRegistry _registry;
  late final KbSelectionOverlayController _selectionOverlay;
  late final TextEditingController _inlineTitleController;
  final FocusNode _inlineTitleFocusNode = FocusNode(
    debugLabel: 'kb-inline-title-focus',
  );
  final FocusNode _focusNode = FocusNode(debugLabel: 'kb-live-editor-focus');
  final ScrollController _scrollController = ScrollController();
  final GlobalKey _viewportKey = GlobalKey();
  final GlobalKey _blocksKey = GlobalKey();
  late final KbEditorViewport _viewport;
  KbReadingSpot? _findStart;
  final LayerLink _startHandleLink = LayerLink();
  final LayerLink _endHandleLink = LayerLink();
  final LayerLink _toolbarLink = LayerLink();

  Timer? _markTimer;
  int? _markedBlock;
  TextRange? _markedLine;
  final _caretVisible = KbCaretBlink();
  late KbEditorControls _controls;
  bool _navTitleVisible = false;
  final _committingTitles = <Object>{};
  // On a phone the entire editor route is disposed on Back. Only the
  // open tab owns the weak key; closing it or switching hosts expires the
  // history. Never share a buffer between two mounted editors.
  static final _documents = Expando<DocumentBuffer>();

  static DocumentBuffer? _takeDocument(KbOpenTab tab) {
    final doc = _documents[tab.editorSession];
    _documents[tab.editorSession] = null;
    if (doc == null) return null;
    final raw = tab.workingRawContent;
    if (doc.toMarkdown() == raw || doc.tryUpdateFrontmatter(raw)) return doc;
    return null;
  }

  Object? _loadedSession;
  late List<KbTreeNode> _catalogTree;
  String? _loadedTabKey;
  int _loadedReloadVersion = -1;
  bool _conflictSheetOpen = false;

  @override
  void initState() {
    super.initState();
    final kbState = ref.read(kbProvider);
    final initialTab = kbState.activeTab;
    _inlineTitleController = TextEditingController(
      text: initialTab?.title ?? '',
    );
    final reopened = initialTab == null ? null : _takeDocument(initialTab);
    _controller = KbEditorController(
      document:
          reopened ??
          DocumentBuffer.fromMarkdown(initialTab?.workingRawContent ?? ''),
      wikilinkCatalog: kbState.wikilinkCatalog,
    );
    _loadedTabKey = initialTab?.key;
    _loadedSession = initialTab?.editorSession;
    _catalogTree = kbState.treeNodes;
    _loadedReloadVersion = initialTab?.editorReloadVersion ?? -1;

    _registry = BlockLayoutRegistry();
    _viewport = KbEditorViewport(
      _controller,
      _registry,
      _scrollController,
      _viewportKey,
      _blocksKey,
      _focusNode,
    );
    WidgetsBinding.instance.addObserver(this);
    _inputBridge = KbDeltaInputBridge(controller: _controller);
    _selectionOverlay = KbSelectionOverlayController(
      controller: _controller,
      registry: _registry,
      scrollController: _scrollController,
      viewportKey: _viewportKey,
      startHandleLayerLink: _startHandleLink,
      endHandleLayerLink: _endHandleLink,
      toolbarLayerLink: _toolbarLink,
    );

    _controller.onSyncPlatformInput = _handleSyncPlatformInput;
    _controller.onDocumentEdited = _handleDocumentEdited;
    _controller.onNavigateLink = _handleProjectedLink;
    _controls = _controller.controls;
    _controller.addListener(_onControllerChanged);
    _focusNode.addListener(_onFocusChanged);
    _inlineTitleFocusNode.addListener(_onInlineTitleFocusChanged);
    _scrollController.addListener(_onScrollChanged);

    if (widget.autofocusInlineTitle) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) {
          return;
        }
        _inlineTitleFocusNode.requestFocus();
        _inlineTitleController.selection = TextSelection(
          baseOffset: 0,
          extentOffset: _inlineTitleController.text.length,
        );
      });
    }
  }

  @override
  void didChangeMetrics() => _viewport.revealCaret();

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _viewport.dispose();
    _caretVisible.dispose();
    _find.dispose();
    _composing.dispose();
    _choiceHint.dispose();
    _markTimer?.cancel();
    _scrollController.removeListener(_onScrollChanged);
    _inlineTitleFocusNode.removeListener(_onInlineTitleFocusChanged);
    _focusNode.removeListener(_onFocusChanged);
    _controller.removeListener(_onControllerChanged);
    _controller.onSyncPlatformInput = null;
    _controller.onDocumentEdited = null;
    _controller.onNavigateLink = null;
    _inputBridge.closeConnection();
    _selectionOverlay.dispose();
    _inlineTitleFocusNode.dispose();
    _inlineTitleController.dispose();
    _focusNode.dispose();
    _scrollController.dispose();
    final session = _loadedSession;
    if (session != null && (_controller.canUndo || _controller.canRedo)) {
      final doc = _controller.document;
      doc.finishPreedit(commit: false);
      _documents[session] = doc;
    }
    _controller.dispose();
    super.dispose();
  }

  void _syncActiveTabIfNeeded(KbState kbState) {
    final tab = kbState.activeTab;
    // 目录只在整棵树更新时重建一次。输入和光标闪烁不需要遍历全库。
    if (!identical(_catalogTree, kbState.treeNodes)) {
      _catalogTree = kbState.treeNodes;
      _controller.setWikilinkCatalog(kbState.wikilinkCatalog);
    }
    final previous = _loadedSession;
    final switched = !identical(previous, tab?.editorSession);
    if (!switched &&
        tab?.key == _loadedTabKey &&
        (tab?.editorReloadVersion ?? -1) == _loadedReloadVersion) {
      return;
    }

    if (switched) {
      _viewport.leave();
      _find.hide(reset: true);
      _findStart = null;
      _viewport.back.value = null;
    }
    if (switched && previous != null) {
      _documents[previous] = _controller.document;
      if (_inlineTitleFocusNode.hasFocus) {
        final draft = _inlineTitleController.text;
        _inlineTitleFocusNode.unfocus();
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) unawaited(_saveTitle(previous, draft));
        });
      }
    }
    _loadedSession = tab?.editorSession;
    _loadedTabKey = tab?.key;
    _loadedReloadVersion = tab?.editorReloadVersion ?? -1;
    if (switched) {
      _navTitleVisible = false;
      _markedBlock = null;
      _markTimer?.cancel();
    }
    if (tab == null) {
      _controller.loadMarkdown('');
      _inlineTitleController.clear();
      return;
    }
    if (switched) {
      final restored = _takeDocument(tab);
      _controller.loadDocument(
        restored ?? DocumentBuffer.fromMarkdown(tab.workingRawContent),
      );
    } else {
      final doc = _controller.document;
      final raw = tab.workingRawContent;
      if (doc.toMarkdown() != raw && !doc.tryUpdateFrontmatter(raw)) {
        _controller.loadMarkdown(raw);
      }
    }
    if ((switched || !_inlineTitleFocusNode.hasFocus) &&
        _inlineTitleController.text != tab.title) {
      _inlineTitleController.text = tab.title;
    }
  }

  void _onInlineTitleFocusChanged() {
    if (!_inlineTitleFocusNode.hasFocus) {
      unawaited(_commitInlineTitleRename());
    }
  }

  Future<void> _commitInlineTitleRename() async {
    final session = _loadedSession;
    if (!mounted || session == null) return;
    await _saveTitle(session, _inlineTitleController.text);
  }

  Future<void> _saveTitle(Object session, String value) async {
    final current = ref.read(kbProvider);
    final tab = current.openTabs
        .where((t) => identical(t.editorSession, session))
        .firstOrNull;
    if (tab == null || !_committingTitles.add(session)) return;
    final raw = value.replaceAll('\n', ' ').replaceAll('\r', ' ').trim();
    try {
      if (raw.isNotEmpty && raw != tab.title) {
        await ref.read(kbProvider.notifier).renameTabInlineTitle(tab.key, raw);
      }
    } finally {
      _committingTitles.remove(session);
      if (mounted &&
          identical(session, _loadedSession) &&
          !_inlineTitleFocusNode.hasFocus) {
        final active = ref.read(kbProvider).activeTab;
        if (active != null &&
            identical(active.editorSession, session) &&
            _inlineTitleController.text != active.title) {
          _inlineTitleController.text = active.title;
        }
      }
    }
  }

  void _handleInlineTitleSubmitted(String _) {
    final session = _loadedSession;
    unawaited(_commitInlineTitleRename());
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && identical(session, _loadedSession)) _focusBodyStart();
    });
  }

  void _focusBodyStart() {
    if (_controller.mode == ViewMode.reading) {
      _inlineTitleFocusNode.unfocus();
      return;
    }
    final doc = _controller.document;
    if (doc.blockCount > 0) {
      _controller.setCaret(doc.blockAt(0).id, 0);
    }
    _activateEditorFocus();
  }

  String _inlinePropsSummary(KbState kbState, KbOpenTab tab) {
    final slug = tab.workingNoteType;
    String? typeLabel;
    if (slug != null && slug.isNotEmpty) {
      typeLabel = slug;
      for (final t in kbState.noteTypes) {
        if (t.slug == slug) {
          typeLabel = t.name;
          break;
        }
      }
    }
    final count = tab.userPropertyCount;
    if (typeLabel != null && count > 0) {
      return '属性 · $typeLabel · $count';
    }
    if (typeLabel != null) {
      return '属性 · $typeLabel';
    }
    return '属性 · $count';
  }

  void _handleDocumentEdited(MarkdownSnapshot body) {
    final key = _loadedTabKey;
    if (key == null) {
      return;
    }
    _viewport.back.value = null;
    ref.read(kbProvider.notifier).editTabSnapshot(key, body);
  }

  void _handleNavigateLink(String target) => unawaited(_followLink(target));

  void _handleProjectedLink(ProjectedLink link) {
    if (_controller.isComposing || !mounted) return;
    switch (link.kind) {
      case ProjectedLinkKind.tag:
        unawaited(_showTagResults(link.target.replaceFirst(RegExp(r'^#'), '')));
      case ProjectedLinkKind.external:
        final uri = Uri.tryParse(link.target);
        if (uri != null && (uri.hasScheme || uri.hasAuthority)) {
          unawaited(_showWebLink(uri, link.target));
        } else {
          unawaited(_followLink(link.target, markdown: true));
        }
      case ProjectedLinkKind.wikilink:
      case ProjectedLinkKind.embed:
        _handleNavigateLink(link.target);
    }
  }

  Future<void> _showTagResults(String tag) async {
    final previous = ref.read(kbProvider);
    final owner = previous.activeTab;
    if (owner == null || tag.isEmpty) return;
    final notifier = ref.read(kbProvider.notifier);
    if (previous.activeKbId != owner.kbId) await notifier.selectKb(owner.kbId);
    if (!mounted ||
        ref.read(kbProvider).activeKbId != owner.kbId ||
        ref.read(kbProvider).activeTabKey != owner.key) {
      return;
    }
    FocusScope.of(context).unfocus();
    unawaited(
      notifier.searchNotes(
        text: '',
        tag: tag,
        clearType: true,
        clearFolder: true,
      ),
    );
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      builder: (ctx) => Padding(
        padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(ctx).bottom),
        child: FractionallySizedBox(
          heightFactor: 0.82,
          child: KbBrowserPane(
            searchActive: true,
            onSearchActiveChanged: (_) => Navigator.of(ctx).pop(),
            onNoteOpened: (_, {autofocusInlineTitle = false}) =>
                Navigator.of(ctx).pop(),
          ),
        ),
      ),
    );
    if (!mounted || ref.read(kbProvider).activeKbId != owner.kbId) return;
    notifier.clearSearch();
    if (previous.activeKbId == owner.kbId &&
        (previous.searchQueryText.isNotEmpty ||
            previous.searchTagFilter != null ||
            previous.searchFolderPrefix != null ||
            previous.searchTypeFilter != null)) {
      await notifier.searchNotes(
        text: previous.searchQueryText,
        tag: previous.searchTagFilter,
        folderPrefix: previous.searchFolderPrefix,
        noteType: previous.searchTypeFilter,
      );
    }
  }

  Future<void> _showWebLink(Uri uri, String address) async {
    final canOpen =
        uri.isScheme('https') && uri.host.isNotEmpty && uri.userInfo.isEmpty;
    final open = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(canOpen ? '打开外部网页' : '外部链接'),
        content: SingleChildScrollView(child: SelectableText(address)),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: const Text('取消'),
          ),
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: const Text('复制链接'),
          ),
          if (canOpen)
            FilledButton(
              onPressed: () => Navigator.of(ctx).pop(true),
              child: const Text('用浏览器打开'),
            ),
        ],
      ),
    );
    if (!mounted || open == null) return;
    if (!open) {
      await Clipboard.setData(ClipboardData(text: address));
      return;
    }
    try {
      if (await launchUrl(uri, mode: LaunchMode.externalApplication)) return;
    } on Exception {
      // Fall through to the same recovery message as a declined launch.
    }
    if (mounted) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('无法打开浏览器，可复制链接后重试。')));
    }
  }

  Future<void> _followLink(String target, {bool markdown = false}) async {
    final notifier = ref.read(kbProvider.notifier);
    final source = ref.read(kbProvider).activeTab;
    if (source == null || _controller.isComposing) return;
    final choices = markdown
        ? const <String>[]
        : notifier.wikilinkCandidates(target);
    KbOpenTab? opened;
    if (markdown && !target.startsWith('#')) {
      final relative = kbMarkdownDestination(
        source.relPath,
        target.split('#').first,
      );
      if (relative != null) {
        opened = await notifier.openNote(relative, kbId: source.kbId);
      }
      if (opened == null && mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('未找到对应的 Markdown 笔记，请检查链接路径。')),
        );
      }
    } else if (choices.length > 1) {
      final path = await showModalBottomSheet<String>(
        context: context,
        builder: (ctx) => SafeArea(
          child: ListView.builder(
            shrinkWrap: true,
            itemCount: choices.length + 1,
            itemBuilder: (_, i) {
              if (i == 0) {
                return const ListTile(title: Text('有多篇同名笔记，请选择路径'));
              }
              return ListTile(
                title: Text(choices[i - 1]),
                onTap: () => Navigator.of(ctx).pop(choices[i - 1]),
              );
            },
          ),
        ),
      );
      if (path == null ||
          !mounted ||
          ref.read(kbProvider).activeTabKey != source.key) {
        return;
      }
      opened = await notifier.openNote(path, kbId: source.kbId);
    } else {
      opened = await notifier.openWikilinkTarget(target);
    }
    if (!mounted || opened == null) return;
    final link = target.split('|').first;
    final hash = link.indexOf('#');
    if (hash < 0 || hash + 1 == link.length) return;
    final key = opened.key;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || key != _loadedTabKey || _controller.isComposing) return;
      final index = kbAnchorBlockIndex(
        _controller.blocks,
        link.substring(hash + 1),
      );
      if (index == null) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('未找到对应的标题或段落。')));
      } else {
        _jumpToBlock(index);
      }
    });
    WidgetsBinding.instance.scheduleFrame();
  }

  void _jumpToBlock(int index, {int? offset}) {
    if (index < 0 || index >= _controller.blockCount) return;
    final key = _loadedTabKey;
    final id = _controller.document.blockAt(index).id;
    final block = _controller.document.blockAt(index);
    if (block.isTaskItem && _controller.mode != ViewMode.source) {
      // Placing the cursor on the Markdown prefix exposes "- [ ]".
      // A navigation jump should leave the interactive checkmark in place.
      _controller.setCaret(id, block.source.length);
    } else if (offset != null) {
      _controller.setCaret(id, offset);
    } else {
      _controller.jumpToBlockIndex(index);
    }
    _markedLine = null;
    if (offset != null && block.source.contains('\n')) {
      final end = block.source.indexOf('\n', offset);
      _markedLine = TextRange(
        start: offset,
        end: end < 0 ? block.source.length : end,
      );
    }
    _markTimer?.cancel();
    setState(() => _markedBlock = id);
    _markTimer = Timer(const Duration(milliseconds: 1700), () {
      if (mounted) {
        setState(() => _markedBlock = null);
      }
    });
    if (offset == null) {
      _reveal(index, id, key);
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _markedBlock == id) {
          _reveal(index, id, key, sourceOffset: offset);
        }
      });
    }
  }

  void _reveal(
    int index,
    int id,
    String? key, {
    bool searching = false,
    int? sourceOffset,
  }) {
    if (!_scrollController.hasClients) return;
    // Estimate a jump for an unmounted SliverList child. Once laid out,
    // reveal its actual bounds rather than relying on uniform row heights.
    void reveal(int attempts) {
      if (!mounted ||
          key != _loadedTabKey ||
          (searching &&
              (!_find.visible ||
                  _find.jumping ||
                  _find.current?.index != index)) ||
          (sourceOffset != null && _markedBlock != id) ||
          !_scrollController.hasClients ||
          index >= _controller.blockCount ||
          _controller.document.blockAt(index).id != id) {
        return;
      }
      final handle = _registry.handleFor(id);
      final target = handle?.blockBoxKey.currentContext;
      if (target != null) {
        final offset = searching ? _find.current?.range.start : sourceOffset;
        if (offset != null && _viewport.revealMatch(id, offset)) {
          return;
        }
        unawaited(
          Scrollable.ensureVisible(
            target,
            alignment: 0.15,
            duration: searching
                ? Duration.zero
                : const Duration(milliseconds: 160),
          ),
        );
      } else if (attempts > 0) {
        if (!KbBlockSliver.seek(_blocksKey, index, _scrollController)) {
          final max = _scrollController.position.maxScrollExtent;
          final fraction = index / _controller.blockCount;
          _scrollController.jumpTo((max * fraction).clamp(0.0, max));
        }
        WidgetsBinding.instance.addPostFrameCallback(
          (_) => reveal(attempts - 1),
        );
      }
    }

    reveal(2);
  }

  bool _waitingForChoice() {
    if (!_controller.isComposing) return false;
    _choiceHint.value = true;
    if (!_focusNode.hasPrimaryFocus) _activateEditorFocus();
    return true;
  }

  void _openFind() {
    if (_waitingForChoice()) return;
    _focusNode.unfocus();
    _inlineTitleFocusNode.unfocus();
    if (!_find.visible) _findStart = _viewport.capture();
    _markTimer?.cancel();
    _markedBlock = null;
    _find.show(_controller.document);
  }

  void _openLine() {
    if (_waitingForChoice() || _find.composing) return;
    if (!_find.visible) {
      _focusNode.unfocus();
      _inlineTitleFocusNode.unfocus();
      _findStart = _viewport.capture();
    }
    _markTimer?.cancel();
    _markedBlock = null;
    _find.showLine(
      _controller.document,
      _viewport.capture()?.anchor?.blockIndex ?? 0,
    );
  }

  void _goToLine() {
    final target = _find.destination;
    if (!_find.jumping ||
        target == null ||
        _find.composing ||
        _waitingForChoice()) {
      return;
    }
    final index = _controller.document.indexOfBlock(target.blockId);
    if (index < 0) return;
    _viewport.remember(_findStart, index);
    _closeFind();
    _jumpToBlock(index, offset: target.utf16Offset);
  }

  void _dismissFind() {
    if (!_find.dismissPanel()) _closeFind();
  }

  void _closeFind() {
    if (!_find.visible) return;
    _find.focus.unfocus();
    _find.replacementFocus.unfocus();
    _find.lineFocus.unfocus();
    _findStart = null;
    setState(_find.hide);
  }

  void _returnToPlace() {
    final spot = _viewport.back.value;
    if (spot == null || _waitingForChoice()) return;
    _viewport.back.value = null;
    _markTimer?.cancel();
    if (_markedBlock != null) setState(() => _markedBlock = null);
    _viewport.restore(spot);
  }

  void _refreshFind(bool reveal) {
    if (!mounted || !_find.visible) return;
    setState(() {});
    final match = _find.current;
    final key = _loadedTabKey;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted ||
          !_find.visible ||
          _find.jumping ||
          key != _loadedTabKey ||
          match == null ||
          _find.current != match) {
        return;
      }
      if (_find.listOpen && _find.scroll.hasClients) {
        final position = _find.scroll.position;
        final offset = _find.index * 44.0;
        if (offset < position.pixels ||
            offset + 44 > position.pixels + position.viewportDimension) {
          _find.scroll.jumpTo(offset.clamp(0, position.maxScrollExtent));
        }
      }
      if (reveal && match.index < _controller.blockCount) {
        _viewport.remember(_findStart, match.index);
        _reveal(
          match.index,
          _controller.document.blockAt(match.index).id,
          key,
          searching: true,
        );
      }
    });
  }

  void _handleSyncPlatformInput() {
    if (_focusNode.hasPrimaryFocus && _controller.mode != ViewMode.reading) {
      _inputBridge.openOrSyncConnection();
    } else if (_controller.mode == ViewMode.reading) {
      _inputBridge.closeConnection();
    }
  }

  void _onFocusChanged() {
    if (_focusNode.hasPrimaryFocus && _controller.mode != ViewMode.reading) {
      _inputBridge.openOrSyncConnection();
      _caretVisible.start();
      _viewport.revealCaret();
    } else {
      _caretVisible.stop();
      _inputBridge.closeConnection();
      _selectionOverlay.hide();
    }
    if (mounted) {
      setState(() {});
    }
  }

  void _onControllerChanged() {
    if (!mounted) {
      return;
    }
    _caretVisible.touch();
    _viewport.revealCaret();
    _composing.value = _controller.isComposing;
    if (!_controller.isComposing) _choiceHint.value = false;
    _find.follow(_controller.document);
    final next = _controller.controls;
    final changed = _controls != next;
    _controls = next;
    if (!changed && _controller.selection.isCollapsed) return;
    setState(() {});
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) {
        return;
      }
      if (!_controller.selection.isCollapsed) {
        _selectionOverlay.syncOverlay(context, showToolbar: true);
        setState(() {});
      } else {
        _selectionOverlay.hide();
      }
    });
  }

  void _onScrollChanged() {
    if (!mounted) {
      return;
    }
    final nextVisible =
        _scrollController.hasClients && _scrollController.offset > 44.0;
    var needsRebuild = false;
    if (nextVisible != _navTitleVisible) {
      _navTitleVisible = nextVisible;
      needsRebuild = true;
    }
    if (!_controller.selection.isCollapsed) {
      _selectionOverlay.syncOverlay(context, showToolbar: false);
      needsRebuild = true;
    }
    if (needsRebuild) {
      setState(() {});
    }
  }

  void _activateEditorFocus() {
    if (_controller.mode == ViewMode.reading) {
      return;
    }
    if (!_focusNode.hasPrimaryFocus) {
      _focusNode.requestFocus();
    }
    _inputBridge.openOrSyncConnection();
  }

  void _handleCanvasEmptyTap() {
    if (_waitingForChoice()) return;
    if (_find.visible) _closeFind();
    if (_controller.mode == ViewMode.reading) {
      return;
    }
    final doc = _controller.document;
    if (doc.blockCount > 0) {
      final last = doc.blockAt(doc.blockCount - 1);
      _controller.setCaret(last.id, last.source.length);
    }
    _activateEditorFocus();
  }

  void _handleBlockTap(BlockNode block, DocPos pos, ProjectedLink? hitLink) {
    if (_waitingForChoice()) return;
    if (_find.visible) _closeFind();
    if (hitLink != null && _controller.mode != ViewMode.source) {
      final activeSel = _controller.document.selectionRangeInBlock(block.id);
      final alreadyEditing =
          _controller.mode != ViewMode.reading &&
          activeSel != null &&
          hitLink.range.intersectsClosed(activeSel.start, activeSel.end);
      if (!alreadyEditing) {
        _controller.handleLinkTap(
          blockId: block.id,
          link: hitLink,
          tapOffsetUtf16: pos.utf16Offset,
        );
        return;
      }
    }
    _controller.setCaret(pos.blockId, pos.utf16Offset);
    _activateEditorFocus();
  }

  void _handleBlockLongPress(BlockNode block, DocPos pos) {
    if (_waitingForChoice()) return;
    if (_find.visible) _closeFind();
    final src = block.source;
    if (src.isEmpty) {
      _controller.setCaret(pos.blockId, 0);
      return;
    }
    var start = pos.utf16Offset.clamp(0, src.length);
    var end = start;
    while (start > 0 && !_isWordBreak(src.codeUnitAt(start - 1))) {
      start -= 1;
    }
    while (end < src.length && !_isWordBreak(src.codeUnitAt(end))) {
      end += 1;
    }
    if (start == end) {
      start = (pos.utf16Offset - 1).clamp(0, src.length);
      end = (pos.utf16Offset + 1).clamp(start, src.length);
    }
    _controller.setSelection(
      DocSelection(
        anchor: DocPos(blockId: block.id, utf16Offset: start),
        focus: DocPos(blockId: block.id, utf16Offset: end),
      ),
    );
    _activateEditorFocus();
  }

  bool _isWordBreak(int cu) =>
      cu == 0x20 || cu == 0x0A || cu == 0x09 || cu == 0x3002 || cu == 0xFF0C;

  void _switchModePreservingAnchor(ViewMode nextMode) {
    if (_controller.mode == nextMode) {
      return;
    }
    final viewportBox =
        _viewportKey.currentContext?.findRenderObject() as RenderBox?;
    final anchor = viewportBox != null
        ? _registry.captureScrollAnchor(viewportBox, _controller.document)
        : null;

    _controller.setMode(nextMode);

    if (anchor != null && _scrollController.hasClients) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || !_scrollController.hasClients) {
          return;
        }
        final box =
            _viewportKey.currentContext?.findRenderObject() as RenderBox?;
        final handle = _registry.handleFor(anchor.blockId);
        final rect = handle?.globalBlockRect();
        if (box == null || rect == null) {
          return;
        }
        final viewportTop = box.localToGlobal(Offset.zero).dy;
        final delta = (rect.top - viewportTop) - anchor.offsetFromViewportTop;
        if (delta.abs() > 1.0) {
          final target = (_scrollController.offset + delta).clamp(
            _scrollController.position.minScrollExtent,
            _scrollController.position.maxScrollExtent,
          );
          _scrollController.jumpTo(target);
        }
      });
    }
  }

  Future<void> _handleEditTableCell(
    BlockNode block,
    int row,
    int col,
    String currentValue,
  ) async {
    final saved = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      builder: (_) => _KbTableCellEditorSheet(
        row: row,
        col: col,
        initialValue: currentValue,
      ),
    );
    if (saved != null && mounted) {
      _controller.updateTableCell(block.id, row, col, saved);
    }
  }

  Future<void> _openConflictSheet(KbOpenTab tab) async {
    final conflict = tab.activeConflict;
    if (conflict == null || _conflictSheetOpen || !mounted) {
      return;
    }
    _conflictSheetOpen = true;
    try {
      await showModalBottomSheet<void>(
        context: context,
        isScrollControlled: true,
        builder: (_) => KbConflictResolutionSheet(
          tab: tab,
          conflict: conflict,
          onKeepLocal: () async {
            await ref
                .read(kbProvider.notifier)
                .resolveConflictKeepLocal(tab.key);
          },
          onUseRemote: () =>
              ref.read(kbProvider.notifier).resolveConflictUseRemote(tab.key),
          onSaveAsCopy: () async {
            await ref
                .read(kbProvider.notifier)
                .resolveConflictSaveAsCopy(tab.key);
          },
        ),
      );
    } finally {
      _conflictSheetOpen = false;
    }
  }

  Future<void> _openInspectorSheet(
    KbOpenTab tab, {
    KbInspectorTab initialTab = KbInspectorTab.backlinks,
  }) async {
    if (_waitingForChoice()) return;
    _focusNode.unfocus();
    final origin = _viewport.capture();
    final blockIndex = _viewport.currentSection(origin);
    await showModalBottomSheet<void>(
      context: context,
      useSafeArea: true,
      isScrollControlled: true,
      builder: (_) => KbInspectorSheet(
        tab: tab,
        document: () => _controller.document,
        currentSection: blockIndex,
        allowReorder: _controller.mode != ViewMode.reading,
        initialTab: initialTab,
        onOpenNotePath: _handleNavigateLink,
        onJumpToHeadingBlock: (index) {
          if (!mounted || !identical(_loadedSession, tab.editorSession)) return;
          _viewport.remember(origin, index);
          _jumpToBlock(index);
        },
      ),
    );
  }

  Future<void> _openFrontmatterSheet(KbOpenTab tab) async {
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (_) => KbFrontmatterSheet(
        tabKey: tab.key,
        readOnly: _controller.mode == ViewMode.reading,
      ),
    );
  }

  Future<void> _insertTemplateAtCaret(KbOpenTab tab) async {
    final snippet = await showKbTemplateInsertSheet(
      context,
      ref,
      currentRelPath: tab.relPath,
      currentTitle: tab.title,
    );
    if (snippet == null || snippet.isEmpty || !mounted) {
      return;
    }
    _controller.replaceSelection(snippet);
    _activateEditorFocus();
  }

  Future<void> _showOpenTabsSheet(KbState kbState) async {
    if (_waitingForChoice()) return;
    final colors = PigcodeColors.of(context);
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (sheetCtx) => SafeArea(
        top: false,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.6,
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 14, 12, 10),
                child: Row(
                  children: <Widget>[
                    Text(
                      '已打开的笔记',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    IconButton(
                      onPressed: () => Navigator.of(sheetCtx).pop(),
                      icon: Icon(
                        Icons.close_rounded,
                        size: 20,
                        color: colors.textMuted,
                      ),
                    ),
                  ],
                ),
              ),
              const PigcodeHairline(),
              Flexible(
                child: ListView.separated(
                  shrinkWrap: true,
                  itemCount: kbState.openTabs.length,
                  separatorBuilder: (_, _) => const PigcodeHairline(indent: 20),
                  itemBuilder: (_, index) {
                    final item = kbState.openTabs[index];
                    final isActive = item.key == kbState.activeTabKey;
                    return ListTile(
                      key: ValueKey<String>('kb-editor-tab-${item.relPath}'),
                      contentPadding: const EdgeInsets.fromLTRB(20, 2, 8, 2),
                      title: Row(
                        children: <Widget>[
                          if (item.saveStatus == KbSaveStatus.conflict)
                            Padding(
                              padding: const EdgeInsets.only(right: 8),
                              child: PigcodeStatusDot(
                                color: colors.danger,
                                size: 6,
                              ),
                            )
                          else if (item.isDirty)
                            Padding(
                              padding: const EdgeInsets.only(right: 8),
                              child: PigcodeStatusDot(
                                color: colors.warning,
                                size: 6,
                              ),
                            ),
                          Expanded(
                            child: Text(
                              item.title,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 14.5,
                                fontWeight: isActive
                                    ? FontWeight.w600
                                    : FontWeight.w400,
                                color: colors.textPrimary,
                              ),
                            ),
                          ),
                        ],
                      ),
                      subtitle: Text(
                        item.relPath,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(fontSize: 12, color: colors.textMuted),
                      ),
                      trailing: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          if (isActive)
                            Icon(
                              Icons.check_rounded,
                              size: 18,
                              color: colors.textPrimary,
                            ),
                          IconButton(
                            key: ValueKey<String>(
                              'kb-editor-tab-close-${item.relPath}',
                            ),
                            tooltip: '关闭标签页',
                            onPressed: () async {
                              Navigator.of(sheetCtx).pop();
                              final closed = await ref
                                  .read(kbProvider.notifier)
                                  .closeTab(item.key);
                              if (!mounted || !closed) return;
                              if (ref.read(kbProvider).openTabs.isEmpty &&
                                  widget.showBackToBrowser) {
                                widget.onBackToBrowser?.call();
                              }
                            },
                            icon: Icon(
                              Icons.close_rounded,
                              size: 16,
                              color: colors.textMuted,
                            ),
                          ),
                        ],
                      ),
                      onTap: () {
                        Navigator.of(sheetCtx).pop();
                        ref.read(kbProvider.notifier).activateTab(item.key);
                      },
                    );
                  },
                ),
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
  }

  Future<void> _showMoreMenuSheet(KbState kbState, KbOpenTab tab) async {
    final colors = PigcodeColors.of(context);
    final isSource = _controller.mode == ViewMode.source;
    final isBookmarked = kbState.isBookmarked(tab.relPath);
    final propCount = tab.userPropertyCount;
    final diagCount = tab.note.diagnostics.length;

    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (sheetCtx) => SafeArea(
        top: false,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 14, 20, 10),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      tab.title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      tab.relPath,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12, color: colors.textMuted),
                    ),
                  ],
                ),
              ),
              const PigcodeHairline(),
              if (tab.saveStatus == KbSaveStatus.conflict) ...<Widget>[
                _MoreMenuRow(
                  key: const ValueKey<String>('kb-menu-resolve-conflict'),
                  icon: Icons.warning_amber_rounded,
                  label: '解决版本冲突',
                  iconColor: colors.danger,
                  labelColor: colors.danger,
                  onTap: () {
                    Navigator.of(sheetCtx).pop();
                    unawaited(_openConflictSheet(tab));
                  },
                ),
                const PigcodeHairline(indent: 52),
              ],
              if (tab.isDirty && kbState.isOnline) ...<Widget>[
                _MoreMenuRow(
                  key: const ValueKey<String>('kb-menu-save-now'),
                  icon: Icons.save_outlined,
                  label: '立即保存',
                  onTap: () {
                    Navigator.of(sheetCtx).pop();
                    unawaited(
                      ref.read(kbProvider.notifier).saveTabNow(tab.key),
                    );
                  },
                ),
                const PigcodeHairline(indent: 52),
              ],
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-source-mode'),
                icon: Icons.code_rounded,
                label: '源码模式',
                trailing: Switch.adaptive(
                  value: isSource,
                  onChanged: (next) {
                    Navigator.of(sheetCtx).pop();
                    _switchModePreservingAnchor(
                      next ? ViewMode.source : ViewMode.livePreview,
                    );
                  },
                ),
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  _switchModePreservingAnchor(
                    isSource ? ViewMode.livePreview : ViewMode.source,
                  );
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-properties'),
                icon: Icons.tune_rounded,
                label: tab.hasVisibleProperties ? '笔记属性' : '添加属性',
                trailing: (diagCount > 0 || propCount > 0)
                    ? Row(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          if (diagCount > 0) ...<Widget>[
                            PigcodeStatusDot(color: colors.warning, size: 6),
                            const SizedBox(width: 6),
                          ],
                          if (propCount > 0)
                            Text(
                              '$propCount',
                              style: TextStyle(
                                fontSize: 13,
                                color: colors.textMuted,
                              ),
                            ),
                        ],
                      )
                    : null,
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(_openFrontmatterSheet(tab));
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-inspector'),
                icon: Icons.hub_outlined,
                label: '反链与大纲',
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(_openInspectorSheet(tab));
                },
              ),
              const PigcodeHairline(indent: 52),
              if (kbState.kbs.where((k) => k.id == tab.kbId).firstOrNull
                  case final library?) ...[
                _MoreMenuRow(
                  key: const ValueKey('kb-menu-review'),
                  icon: Icons.fact_check_outlined,
                  label: '知识复核与关联文件',
                  enabled:
                      kbState.isOnline &&
                      !tab.isDirty &&
                      tab.activeConflict == null,
                  onTap: () {
                    Navigator.of(sheetCtx).pop();
                    unawaited(
                      KbReviewPage.open(
                        context,
                        library,
                        noteKey: tab.note.summary.noteKey,
                      ),
                    );
                  },
                ),
                const PigcodeHairline(indent: 52),
              ],
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-history'),
                icon: Icons.history_rounded,
                label: '版本历史',
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(
                    _openInspectorSheet(
                      tab,
                      initialTab: KbInspectorTab.history,
                    ),
                  );
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-bookmark'),
                icon: isBookmarked
                    ? Icons.bookmark_rounded
                    : Icons.bookmark_border_rounded,
                label: isBookmarked ? '取消书签' : '加入书签',
                enabled: kbState.isOnline,
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(
                    ref
                        .read(kbProvider.notifier)
                        .toggleBookmark(relPath: tab.relPath, title: tab.title),
                  );
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-send-to-thread'),
                icon: Icons.chat_bubble_outline_rounded,
                label: '发送到会话',
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  ref
                      .read(kbProvider.notifier)
                      .stageThreadMention(
                        KbMentionRef.note(
                          kbId: tab.kbId,
                          relPath: tab.relPath,
                          noteKey: tab.note.summary.noteKey,
                          contentSha256: tab.note.contentSha256,
                          label: tab.title,
                        ),
                      );
                  widget.onNavigateToThreads?.call();
                },
              ),
              const PigcodeHairline(indent: 52),
              if (tab.note.source case final origin?
                  when origin.threadId != null) ...[
                _MoreMenuRow(
                  key: const ValueKey('kb-menu-origin'),
                  label: '查看来源会话',
                  icon: Icons.link_rounded,
                  onTap: () {
                    Navigator.of(sheetCtx).pop();
                    final summary = ref
                        .read(sidebarProvider)
                        .findThread(origin.threadId!);
                    if (summary == null ||
                        summary.hostId != origin.hostId ||
                        summary.projectId != origin.projectId ||
                        ref.read(connectionProvider).activeHostId !=
                            origin.hostId) {
                      ScaffoldMessenger.of(context).showSnackBar(
                        const SnackBar(content: Text('来源会话已不可用，请在原主机和项目中核对。')),
                      );
                      return;
                    }
                    unawaited(
                      Navigator.of(context).push<void>(
                        MaterialPageRoute<void>(
                          builder: (_) => ThreadPage(
                            threadId: summary.id,
                            initialSummary: summary,
                            verifyThreadState: true,
                          ),
                        ),
                      ),
                    );
                  },
                ),
                const PigcodeHairline(indent: 52),
              ],
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-insert-image'),
                icon: Icons.image_outlined,
                label: '插入图片',
                enabled:
                    kbState.isOnline && _controller.mode != ViewMode.reading,
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(_uploadAndInsertImage(tab));
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-rename'),
                icon: Icons.drive_file_rename_outline_rounded,
                label: '重命名',
                enabled: kbState.isOnline,
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(
                    showKbRenameNoteDialog(
                      context,
                      ref,
                      tab.relPath,
                      kbId: tab.kbId,
                    ),
                  );
                },
              ),
              const PigcodeHairline(indent: 52),
              _MoreMenuRow(
                key: const ValueKey<String>('kb-menu-delete'),
                icon: Icons.delete_outline_rounded,
                label: '移入回收站',
                iconColor: colors.danger,
                labelColor: colors.danger,
                enabled: kbState.isOnline,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  final deleted = await confirmKbDeleteNoteDialog(
                    context,
                    ref,
                    tab.relPath,
                    kbId: tab.kbId,
                  );
                  if (deleted &&
                      mounted &&
                      ref.read(kbProvider).openTabs.isEmpty &&
                      widget.showBackToBrowser) {
                    widget.onBackToBrowser?.call();
                  }
                },
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
  }

  void _showUploadErrorSnackBar(String message) {
    final messenger = ScaffoldMessenger.maybeOf(context);
    if (messenger == null) {
      return;
    }
    messenger
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text(message),
          behavior: SnackBarBehavior.floating,
          duration: const Duration(seconds: 3),
          margin: const EdgeInsets.fromLTRB(16, 0, 16, 56),
        ),
      );
  }

  Future<void> _uploadAndInsertImage(KbOpenTab owner) async {
    final state = ref.read(kbProvider);
    final tab = state.activeTab;
    if (tab == null || !identical(tab.editorSession, owner.editorSession)) {
      return;
    }
    final originalHost = state.hostId;
    final selected = _controller.selection;
    bool originalEditor() {
      if (!mounted) {
        return false;
      }
      final current = ref.read(kbProvider);
      return current.hostId == originalHost &&
          identical(current.activeTab?.editorSession, tab.editorSession) &&
          identical(_loadedSession, tab.editorSession) &&
          current.activeTab?.relPath == tab.relPath &&
          _controller.mode != ViewMode.reading;
    }

    try {
      final picker = ref.read(imageAttachmentPickerProvider);
      final picked = await picker.pickImages(
        source: ImageAttachmentPickSource.gallery,
        maxRemaining: 1,
      );
      if (picked.isEmpty || !originalEditor()) {
        return;
      }
      final image = picked.first;
      final uploaded = await ref
          .read(kbProvider.notifier)
          .uploadAssetBytes(
            kbId: tab.kbId,
            fileName: image.fileName,
            mimeType: image.mimeType ?? 'image/png',
            bytes: image.bytes,
          );
      if (!mounted) {
        return;
      }
      if (uploaded != null) {
        if (ref.read(kbProvider).hostId != originalHost) {
          return;
        }
        if (!originalEditor() ||
            _controller.isComposing ||
            selected != _controller.selection ||
            ref.read(kbProvider).activeTab?.workingRawContent !=
                tab.workingRawContent) {
          ScaffoldMessenger.maybeOf(context)?.showSnackBar(
            SnackBar(
              content: const Text('图片已保存。原文或光标已变动，未自动插入。'),
              action: SnackBarAction(
                label: '复制链接',
                onPressed: () {
                  unawaited(
                    Clipboard.setData(
                      ClipboardData(text: '![[${uploaded.relPath}]]'),
                    ),
                  );
                },
              ),
            ),
          );
          return;
        }
        _controller.replaceSelection('\n![[${uploaded.relPath}]]\n');
      } else {
        final errMsg = ref.read(kbProvider).errorMessage ?? '图片上传失败，请稍后重试。';
        _showUploadErrorSnackBar(errMsg);
      }
    } catch (err) {
      if (!mounted) {
        return;
      }
      final errMsg = '选择图片失败：${describeError(err)}';
      ref.read(kbProvider.notifier).reportError(errMsg);
      _showUploadErrorSnackBar(errMsg);
    }
  }

  KeyEventResult _handleKeyEvent(FocusNode node, KeyEvent event) {
    if (_inlineTitleFocusNode.hasFocus) {
      return KeyEventResult.ignored;
    }
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    final key = event.logicalKey;
    final command =
        HardwareKeyboard.instance.isMetaPressed ||
        HardwareKeyboard.instance.isControlPressed;
    if (command &&
        key == LogicalKeyboardKey.keyL &&
        !_controller.isComposing &&
        !_find.composing) {
      _openLine();
      return KeyEventResult.handled;
    }
    if (_find.visible) {
      if (_find.composing) return KeyEventResult.ignored;
      if (key == LogicalKeyboardKey.escape) {
        _dismissFind();
        return KeyEventResult.handled;
      }
      if ((command && key == LogicalKeyboardKey.keyG) ||
          key == LogicalKeyboardKey.f3) {
        _find.move(HardwareKeyboard.instance.isShiftPressed ? -1 : 1);
        return KeyEventResult.handled;
      }
      if (command && key == LogicalKeyboardKey.keyF) {
        if (_find.jumping) _openFind();
        _find.focus.requestFocus();
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }
    if (_controller.isComposing) {
      if (key == LogicalKeyboardKey.enter ||
          key == LogicalKeyboardKey.escape ||
          key == LogicalKeyboardKey.arrowUp ||
          key == LogicalKeyboardKey.arrowDown ||
          key == LogicalKeyboardKey.tab) {
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }

    final primaryModifier =
        HardwareKeyboard.instance.isMetaPressed ||
        HardwareKeyboard.instance.isControlPressed;
    final shift = HardwareKeyboard.instance.isShiftPressed;

    if (primaryModifier) {
      if (key == LogicalKeyboardKey.keyF) {
        _openFind();
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyS) {
        final tabKey = _loadedTabKey;
        if (tabKey != null) {
          unawaited(ref.read(kbProvider.notifier).saveTabNow(tabKey));
        }
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyZ) {
        if (shift) {
          _controller.redo();
        } else {
          _controller.undo();
        }
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyA) {
        _controller.selectAll();
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyC) {
        final md = _controller.copySelectedMarkdown();
        if (md.isNotEmpty) {
          unawaited(Clipboard.setData(ClipboardData(text: md)));
        }
        return KeyEventResult.handled;
      }
      if (key == LogicalKeyboardKey.keyX) {
        final md = _controller.cutSelectedMarkdown();
        if (md.isNotEmpty) {
          unawaited(Clipboard.setData(ClipboardData(text: md)));
        }
        return KeyEventResult.handled;
      }
    }

    if (key == LogicalKeyboardKey.escape) {
      if (_controller.completion != null) {
        _controller.dismissCompletion();
        return KeyEventResult.handled;
      }
      if (_controller.linkPrompt != null) {
        _controller.dismissLinkPrompt();
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }
    if (key == LogicalKeyboardKey.enter) {
      if (_controller.completion != null &&
          _controller.completion!.items.isNotEmpty) {
        _controller.acceptCompletion();
      } else {
        _controller.splitBlockAtCaret();
      }
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.backspace) {
      _controller.backspace();
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowUp) {
      if (_controller.completion != null) {
        _controller.moveCompletionSelection(-1);
        return KeyEventResult.handled;
      }
      final moved = _registry.moveVertically(
        current: _controller.selection.focus,
        direction: -1,
        preferredVisualX: _controller.preferredVisualX,
        doc: _controller.document,
      );
      if (moved != null) {
        _controller.setPreferredVisualX(moved.visualX);
        _controller.setSelection(
          shift
              ? DocSelection(
                  anchor: _controller.selection.anchor,
                  focus: moved.pos,
                )
              : DocSelection.collapsed(moved.pos),
          resetPreferredVisualX: false,
        );
      }
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowDown) {
      if (_controller.completion != null) {
        _controller.moveCompletionSelection(1);
        return KeyEventResult.handled;
      }
      final moved = _registry.moveVertically(
        current: _controller.selection.focus,
        direction: 1,
        preferredVisualX: _controller.preferredVisualX,
        doc: _controller.document,
      );
      if (moved != null) {
        _controller.setPreferredVisualX(moved.visualX);
        _controller.setSelection(
          shift
              ? DocSelection(
                  anchor: _controller.selection.anchor,
                  focus: moved.pos,
                )
              : DocSelection.collapsed(moved.pos),
          resetPreferredVisualX: false,
        );
      }
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowLeft) {
      _controller.moveHorizontal(-1, extendSelection: shift);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowRight) {
      _controller.moveHorizontal(1, extendSelection: shift);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.tab && _controller.completion != null) {
      _controller.acceptCompletion();
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watchKbPanels();
    _syncActiveTabIfNeeded(kbState);
    if (kbState.activeTab case final tab?) {
      final target = ref.read(kbProvider.notifier).takeTargetBlock(tab);
      _viewport.enter(
        tab.editorSession,
        restorePosition: target == null && !widget.autofocusInlineTitle,
      );
      if (target != null) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted &&
              identical(tab.editorSession, _loadedSession) &&
              !_controller.isComposing) {
            _jumpToBlock(target);
          }
        });
      }
    }

    ref.listen<KbState>(kbProvider, (prev, next) {
      final prevConflict = prev?.activeTab?.activeConflict;
      final nextTab = next.activeTab;
      if (nextTab != null &&
          nextTab.activeConflict != null &&
          nextTab.activeConflict != prevConflict &&
          !_conflictSheetOpen) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            unawaited(_openConflictSheet(nextTab));
          }
        });
      }
    });

    final tab = kbState.activeTab;
    if (tab == null) {
      return Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(Icons.menu_book_outlined, size: 32, color: colors.textMuted),
            const SizedBox(height: 10),
            Text(
              '从目录树选择一篇笔记开始阅读或编辑',
              style: TextStyle(fontSize: 13.5, color: colors.textMuted),
            ),
          ],
        ),
      );
    }

    final completion = _controller.completion;
    final linkPrompt = _controller.linkPrompt;
    final isReading = _controller.mode == ViewMode.reading;
    final showKeyboardAccessory =
        !_find.visible && _focusNode.hasPrimaryFocus && !isReading;

    final topBar = Container(
      height: 44,
      decoration: BoxDecoration(
        color: colors.canvas,
        border: Border(
          bottom: BorderSide(
            color: _navTitleVisible ? colors.hairline : Colors.transparent,
            width: 0.5,
          ),
        ),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 4),
      child: Row(
        children: <Widget>[
          if (widget.showBackToBrowser && widget.onBackToBrowser != null)
            IconButton(
              key: const ValueKey<String>('kb-editor-back'),
              tooltip: '返回',
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 40, minHeight: 40),
              padding: EdgeInsets.zero,
              onPressed: () {
                if (_waitingForChoice()) return;
                if (_inlineTitleFocusNode.hasFocus) {
                  _inlineTitleFocusNode.unfocus();
                }
                _focusNode.unfocus();
                unawaited(_commitInlineTitleRename());
                widget.onBackToBrowser!.call();
              },
              icon: Icon(
                Icons.arrow_back_ios_new_rounded,
                size: 18,
                color: colors.textPrimary,
              ),
            )
          else
            const SizedBox(width: 12),
          Expanded(
            child: AnimatedOpacity(
              key: const ValueKey<String>('kb-editor-nav-title-opacity'),
              opacity: _navTitleVisible ? 1.0 : 0.0,
              duration: const Duration(milliseconds: 160),
              curve: Curves.easeOut,
              child: IgnorePointer(
                ignoring: !_navTitleVisible,
                child: GestureDetector(
                  key: const ValueKey<String>('kb-editor-title'),
                  behavior: HitTestBehavior.opaque,
                  onTap: tab.saveStatus == KbSaveStatus.conflict
                      ? () => unawaited(_openConflictSheet(tab))
                      : kbState.openTabs.length > 1
                      ? () =>
                            unawaited(_showOpenTabsSheet(ref.read(kbProvider)))
                      : null,
                  child: Row(
                    mainAxisAlignment: widget.showBackToBrowser
                        ? MainAxisAlignment.center
                        : MainAxisAlignment.start,
                    children: <Widget>[
                      Flexible(
                        child: Text(
                          tab.title,
                          key: const ValueKey<String>('kb-editor-nav-title'),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 15,
                            fontWeight: FontWeight.w600,
                            color: colors.textPrimary,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
          if (tab.saveStatus == KbSaveStatus.conflict)
            IconButton(
              key: const ValueKey<String>('kb-editor-conflict-dot'),
              tooltip: '解决版本冲突',
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
              padding: EdgeInsets.zero,
              onPressed: () => unawaited(_openConflictSheet(tab)),
              icon: PigcodeStatusDot(color: colors.danger, size: 7),
            ),
          if (kbState.openTabs.length > 1)
            Padding(
              padding: const EdgeInsets.only(right: 4),
              child: GestureDetector(
                key: const ValueKey<String>('kb-editor-tabs-button'),
                onTap: () =>
                    unawaited(_showOpenTabsSheet(ref.read(kbProvider))),
                child: Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(5),
                    border: Border.all(color: colors.hairline, width: 1),
                  ),
                  child: Text(
                    '${kbState.openTabs.length}',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w500,
                      color: colors.textSecondary,
                    ),
                  ),
                ),
              ),
            ),
          IconButton(
            key: const ValueKey('kb-editor-find'),
            tooltip: '在笔记中查找',
            visualDensity: VisualDensity.compact,
            constraints: const BoxConstraints(minWidth: 38, minHeight: 38),
            padding: EdgeInsets.zero,
            icon: Icon(
              Icons.search_rounded,
              size: 21,
              color: colors.textPrimary,
            ),
            onPressed: _openFind,
          ),
          IconButton(
            key: const ValueKey('kb-editor-outline'),
            tooltip: '本篇大纲',
            visualDensity: VisualDensity.compact,
            constraints: const BoxConstraints(minWidth: 38, minHeight: 38),
            padding: EdgeInsets.zero,
            icon: Icon(
              Icons.format_list_bulleted_rounded,
              size: 21,
              color: colors.textPrimary,
            ),
            onPressed: () => unawaited(
              _openInspectorSheet(tab, initialTab: KbInspectorTab.outline),
            ),
          ),
          IconButton(
            key: const ValueKey<String>('kb-editor-mode-toggle'),
            tooltip: isReading ? '编辑模式' : '阅读模式',
            visualDensity: VisualDensity.compact,
            constraints: const BoxConstraints(minWidth: 38, minHeight: 38),
            padding: EdgeInsets.zero,
            onPressed: () {
              if (_waitingForChoice()) return;
              if (isReading) {
                _switchModePreservingAnchor(ViewMode.livePreview);
              } else {
                _inlineTitleFocusNode.unfocus();
                _focusNode.unfocus();
                _switchModePreservingAnchor(ViewMode.reading);
              }
            },
            icon: Icon(
              isReading ? Icons.edit_outlined : Icons.menu_book_outlined,
              size: 20,
              color: colors.textPrimary,
            ),
          ),
          IconButton(
            key: const ValueKey<String>('kb-editor-more-menu'),
            tooltip: '更多操作',
            visualDensity: VisualDensity.compact,
            constraints: const BoxConstraints(minWidth: 38, minHeight: 38),
            padding: EdgeInsets.zero,
            onPressed: () {
              if (_waitingForChoice()) return;
              final current = ref.read(kbProvider);
              final owner = current.activeTab;
              if (owner != null &&
                  identical(owner.editorSession, tab.editorSession)) {
                unawaited(_showMoreMenuSheet(current, owner));
              }
            },
            icon: Icon(
              Icons.more_horiz_rounded,
              size: 21,
              color: colors.textPrimary,
            ),
          ),
        ],
      ),
    );

    final toolbar = _find.visible
        ? KbNoteFindBar(
            find: _find,
            onClose: _dismissFind,
            editor: isReading || tab.activeConflict != null
                ? null
                : _controller,
            showLine: _openLine,
            jump: _goToLine,
          )
        : topBar;
    return ValueListenableBuilder(
      valueListenable: _composing,
      builder: (context, composing, child) => PopScope(
        canPop: !_find.visible && !composing,
        onPopInvokedWithResult: (didPop, result) {
          if (didPop) {
            _viewport.leave();
            return;
          }
          if (_find.visible) {
            _dismissFind();
          } else {
            _waitingForChoice();
          }
        },
        child: child!,
      ),
      child: Focus(
        focusNode: _focusNode,
        onKeyEvent: _handleKeyEvent,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            if (widget.includeTopSafeArea)
              SafeArea(bottom: false, child: toolbar)
            else
              toolbar,
            // Deduplicated slim 28pt offline/sync strip (invisible when online & synced).
            KbSyncStatusStrip(
              kbState: kbState,
              onNavigateToHosts: widget.onNavigateToHosts,
              onDetails: kbState.hostId == null
                  ? null
                  : () => KbSyncCenter.open(context, kbState.hostId!),
              onRetrySync: () =>
                  unawaited(ref.read(kbProvider.notifier).flushPendingDrafts()),
            ),
            // Auto-saved conflict-copy banners (invisible unless an offline draft conflicted).
            KbConflictCopyBanners(
              notices: kbState.conflictCopyNotices,
              onOpenCopy: (notice) => unawaited(
                ref
                    .read(kbProvider.notifier)
                    .openNote(notice.conflictCopyRelPath, kbId: notice.kbId),
              ),
              onDismiss: (path) =>
                  ref.read(kbProvider.notifier).dismissConflictCopyNotice(path),
            ),
            if (tab.saveStatus == KbSaveStatus.error)
              Container(
                color: colors.dangerTint,
                padding: const EdgeInsets.only(left: 16, right: 6),
                child: Row(
                  children: [
                    Icon(
                      Icons.error_outline_rounded,
                      size: 16,
                      color: colors.danger,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        tab.saveError ?? '未能保存笔记，已保留当前编辑。',
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 12,
                          color: colors.textPrimary,
                        ),
                      ),
                    ),
                    TextButton(
                      key: const ValueKey('kb-save-retry'),
                      onPressed: () => unawaited(
                        ref.read(kbProvider.notifier).saveTabNow(tab.key),
                      ),
                      child: const Text('重试保存'),
                    ),
                  ],
                ),
              ),
            // Only shown when a real third-party remote edit arrived while dirty.
            if (tab.hasPendingRemoteUpdate)
              Container(
                key: const ValueKey<String>('kb-remote-update-banner'),
                decoration: BoxDecoration(
                  color: colors.warningTint,
                  border: Border(
                    bottom: BorderSide(color: colors.warningBorder, width: 0.5),
                  ),
                ),
                padding: const EdgeInsets.fromLTRB(16, 4, 8, 4),
                child: Row(
                  children: <Widget>[
                    Icon(Icons.sync_rounded, size: 14, color: colors.warning),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        '远端已有新版本（r${tab.remotePendingRevision ?? '?'}），保存前请注意合并',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 11.5,
                          color: colors.textPrimary,
                        ),
                      ),
                    ),
                    TextButton(
                      key: const ValueKey<String>('kb-remote-reload-button'),
                      style: TextButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 2,
                        ),
                        minimumSize: const Size(0, 26),
                      ),
                      onPressed: () => unawaited(
                        ref
                            .read(kbProvider.notifier)
                            .reloadTabFromRemote(tab.key),
                      ),
                      child: const Text(
                        '加载远端',
                        style: TextStyle(fontSize: 11.5),
                      ),
                    ),
                  ],
                ),
              ),
            Expanded(
              child: Stack(
                key: _viewportKey,
                children: <Widget>[
                  CustomScrollView(
                    key: ValueKey<String>('kb-editor-scroll-${tab.key}'),
                    controller: _scrollController,
                    slivers: <Widget>[
                      // 1. Canonical Obsidian Editable Inline Title (filename stem).
                      SliverToBoxAdapter(
                        child: Padding(
                          padding: const EdgeInsets.fromLTRB(20, 16, 20, 4),
                          child: TextField(
                            key: const ValueKey<String>('kb-inline-title'),
                            controller: _inlineTitleController,
                            focusNode: _inlineTitleFocusNode,
                            readOnly: isReading || !kbState.isOnline,
                            maxLines: null,
                            keyboardType: TextInputType.text,
                            textInputAction: TextInputAction.done,
                            onChanged: (value) {
                              if (value.contains('\n')) {
                                final clean = value.replaceAll('\n', '');
                                _inlineTitleController.value = TextEditingValue(
                                  text: clean,
                                  selection: TextSelection.collapsed(
                                    offset: clean.length,
                                  ),
                                );
                                _handleInlineTitleSubmitted(clean);
                              }
                            },
                            onSubmitted: _handleInlineTitleSubmitted,
                            style: TextStyle(
                              fontSize: 26,
                              height: 1.3,
                              fontWeight: FontWeight.w600,
                              letterSpacing: -0.3,
                              color: colors.textPrimary,
                            ),
                            decoration: InputDecoration(
                              isDense: true,
                              border: InputBorder.none,
                              enabledBorder: InputBorder.none,
                              focusedBorder: InputBorder.none,
                              filled: false,
                              contentPadding: EdgeInsets.zero,
                              hintText: '无标题',
                              hintStyle: TextStyle(
                                fontSize: 26,
                                height: 1.3,
                                fontWeight: FontWeight.w600,
                                letterSpacing: -0.3,
                                color: colors.textMuted,
                              ),
                            ),
                          ),
                        ),
                      ),
                      // 2. Whisper-quiet collapsed Properties disclosure BELOW Inline
                      //    Title — completely absent (0pt) on plain notes!
                      if (tab.hasVisibleProperties)
                        SliverToBoxAdapter(
                          child: Padding(
                            padding: const EdgeInsets.fromLTRB(20, 2, 20, 4),
                            child: Align(
                              alignment: Alignment.centerLeft,
                              child: InkWell(
                                key: const ValueKey<String>(
                                  'kb-inline-props-trigger',
                                ),
                                onTap: () =>
                                    unawaited(_openFrontmatterSheet(tab)),
                                borderRadius: BorderRadius.circular(6),
                                child: Padding(
                                  padding: const EdgeInsets.symmetric(
                                    vertical: 5,
                                  ),
                                  child: Row(
                                    mainAxisSize: MainAxisSize.min,
                                    children: <Widget>[
                                      Text(
                                        _inlinePropsSummary(kbState, tab),
                                        style: TextStyle(
                                          fontSize: 12.5,
                                          color: colors.textMuted,
                                        ),
                                      ),
                                      if (tab
                                          .note
                                          .diagnostics
                                          .isNotEmpty) ...<Widget>[
                                        const SizedBox(width: 6),
                                        PigcodeStatusDot(
                                          key: const ValueKey<String>(
                                            'kb-inline-props-diag-dot',
                                          ),
                                          color: colors.warning,
                                          size: 6,
                                        ),
                                      ],
                                      const SizedBox(width: 2),
                                      Icon(
                                        Icons.chevron_right_rounded,
                                        size: 15,
                                        color: colors.textMuted,
                                      ),
                                    ],
                                  ),
                                ),
                              ),
                            ),
                          ),
                        ),
                      // 3. Calm editorial Markdown Live Preview body.
                      SliverPadding(
                        padding: const EdgeInsets.fromLTRB(20, 12, 20, 24),
                        sliver: KbBlockSliver(
                          key: _blocksKey,
                          controller: _controller,
                          caretVisible: _caretVisible,
                          builder: (context, block, visible) {
                            final item = KbBlockItemWidget(
                              block: block,
                              findRanges:
                                  _markedBlock == block.id &&
                                      _markedLine != null
                                  ? [_markedLine!]
                                  : _find.ranges[block.id] ?? const [],
                              activeFind: _markedBlock == block.id
                                  ? _markedLine
                                  : _find.current != null &&
                                        _find.current!.index ==
                                            _controller.document.indexOfBlock(
                                              block.id,
                                            )
                                  ? _find.current?.range
                                  : null,
                              controller: _controller,
                              registry: _registry,
                              isEditorFocused: _focusNode.hasPrimaryFocus,
                              caretVisible: visible,
                              onTapPosition: _handleBlockTap,
                              onLongPressPosition: _handleBlockLongPress,
                              onEditTableCell: _handleEditTableCell,
                              embedImageBuilder: (ctx, target) =>
                                  _KbChunkedAssetImage(
                                    kbId: tab.kbId,
                                    relPath: target,
                                  ),
                              onOpenEmbedNote: _handleNavigateLink,
                            );
                            if (_markedBlock != block.id ||
                                _markedLine != null) {
                              return item;
                            }
                            return DecoratedBox(
                              decoration: BoxDecoration(
                                color: colors.warningTint,
                                borderRadius: BorderRadius.circular(5),
                              ),
                              child: item,
                            );
                          },
                        ),
                      ),
                      SliverFillRemaining(
                        hasScrollBody: false,
                        child: GestureDetector(
                          behavior: HitTestBehavior.opaque,
                          onTap: _handleCanvasEmptyTap,
                          child: const SizedBox(height: 160),
                        ),
                      ),
                    ],
                  ),
                  if (!_find.visible &&
                      !_focusNode.hasPrimaryFocus &&
                      !_inlineTitleFocusNode.hasFocus)
                    Positioned(
                      right: 14,
                      bottom: 12,
                      child: KbReturnToPlace(
                        viewport: _viewport,
                        onReturn: _returnToPlace,
                      ),
                    ),
                  Positioned(
                    left: _selectionOverlay.startHandleLocalOffset.dx,
                    top: _selectionOverlay.startHandleLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _startHandleLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                  Positioned(
                    left: _selectionOverlay.endHandleLocalOffset.dx,
                    top: _selectionOverlay.endHandleLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _endHandleLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                  Positioned(
                    left: _selectionOverlay.toolbarLocalOffset.dx,
                    top: _selectionOverlay.toolbarLocalOffset.dy,
                    child: CompositedTransformTarget(
                      link: _toolbarLink,
                      child: const SizedBox.shrink(),
                    ),
                  ),
                ],
              ),
            ),
            if (completion != null && !_controller.isComposing)
              KbCompletionBar(
                session: completion,
                onSelect: (item) {
                  if (item.isSlash && item.id == 'template') {
                    _controller.acceptCompletion(item);
                    unawaited(_insertTemplateAtCaret(tab));
                    return;
                  }
                  _controller.acceptCompletion(item);
                },
                onDismiss: _controller.dismissCompletion,
              )
            else if (linkPrompt != null)
              KbLinkActionBar(
                prompt: linkPrompt,
                onJump: () => _controller.navigateToLink(linkPrompt.link),
                onEdit: () {
                  _controller.editPromptedLink();
                  _activateEditorFocus();
                },
                onDismiss: _controller.dismissLinkPrompt,
              ),
            if (showKeyboardAccessory)
              ValueListenableBuilder(
                valueListenable: _choiceHint,
                builder: (context, showHint, _) => _KbKeyboardAccessoryBar(
                  showChoiceHint: showHint,
                  controller: _controller,
                  canInsertImage: kbState.isOnline,
                  onInsertWikilink: () {
                    if (!_waitingForChoice()) {
                      _controller.replaceSelection('[[');
                    }
                  },
                  onInsertImage: () {
                    if (!_waitingForChoice()) {
                      unawaited(_uploadAndInsertImage(tab));
                    }
                  },
                  onDone: () {
                    if (!_waitingForChoice()) _focusNode.unfocus();
                  },
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _MoreMenuRow extends StatelessWidget {
  const _MoreMenuRow({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.trailing,
    this.iconColor,
    this.labelColor,
    this.enabled = true,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final Widget? trailing;
  final Color? iconColor;
  final Color? labelColor;
  final bool enabled;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final fg = enabled ? (labelColor ?? colors.textPrimary) : colors.textMuted;
    final ic = enabled ? (iconColor ?? colors.textSecondary) : colors.textMuted;
    return InkWell(
      onTap: enabled ? onTap : null,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 13),
        child: Row(
          children: <Widget>[
            Icon(icon, size: 19, color: ic),
            const SizedBox(width: 14),
            Expanded(
              child: Text(label, style: TextStyle(fontSize: 14.5, color: fg)),
            ),
            ?trailing,
          ],
        ),
      ),
    );
  }
}

/// Slim `40pt` monochrome accessory bar anchored directly above the software
/// keyboard while editing (completely invisible while reading or unfocused).
class _KbKeyboardAccessoryBar extends StatelessWidget {
  const _KbKeyboardAccessoryBar({
    required this.showChoiceHint,
    required this.controller,
    required this.canInsertImage,
    required this.onInsertWikilink,
    required this.onInsertImage,
    required this.onDone,
  });

  final KbEditorController controller;
  final bool showChoiceHint;
  final bool canInsertImage;
  final VoidCallback onInsertWikilink;
  final VoidCallback onInsertImage;
  final VoidCallback onDone;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return SafeArea(
      top: false,
      child: Container(
        key: const ValueKey<String>('kb-keyboard-accessory-bar'),
        height: 40,
        decoration: BoxDecoration(
          color: colors.canvas,
          border: Border(top: BorderSide(color: colors.hairline, width: 0.5)),
        ),
        padding: const EdgeInsets.symmetric(horizontal: 8),
        child: showChoiceHint
            ? Row(
                children: [
                  const SizedBox(width: 8),
                  Expanded(
                    child: Semantics(
                      liveRegion: true,
                      child: Text(
                        '请先完成输入法选词',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 13.5,
                          color: colors.textSecondary,
                        ),
                      ),
                    ),
                  ),
                  TextButton(
                    onPressed: () {
                      if (controller.isComposing) controller.undo();
                    },
                    child: Text(
                      '取消选词',
                      style: TextStyle(
                        fontSize: 13.5,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                ],
              )
            : Row(
                children: <Widget>[
                  KbHistoryButtons(
                    controller: controller,
                    undoKey: const ValueKey('kb-kbbar-undo'),
                    redoKey: const ValueKey('kb-kbbar-redo'),
                  ),
                  const SizedBox(width: 4),
                  TextButton(
                    key: const ValueKey<String>('kb-kbbar-wikilink'),
                    style: TextButton.styleFrom(
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                      minimumSize: const Size(0, 32),
                    ),
                    onPressed: onInsertWikilink,
                    child: Text(
                      '[[ 双链',
                      style: TextStyle(
                        fontSize: 13,
                        fontWeight: FontWeight.w500,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-kbbar-insert-image'),
                    tooltip: '插入图片',
                    visualDensity: VisualDensity.compact,
                    constraints: const BoxConstraints(
                      minWidth: 36,
                      minHeight: 36,
                    ),
                    padding: EdgeInsets.zero,
                    onPressed: canInsertImage ? onInsertImage : null,
                    icon: Icon(
                      Icons.image_outlined,
                      size: 19,
                      color: canInsertImage
                          ? colors.textPrimary
                          : colors.textMuted,
                    ),
                  ),
                  const Spacer(),
                  TextButton(
                    key: const ValueKey<String>('kb-kbbar-done'),
                    style: TextButton.styleFrom(
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                      minimumSize: const Size(0, 32),
                    ),
                    onPressed: onDone,
                    child: Text(
                      '完成',
                      style: TextStyle(
                        fontSize: 13.5,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                ],
              ),
      ),
    );
  }
}

/// Chunked asset image preview backed by 32 KiB `kb.asset.readChunk` + SHA-256 LRU cache.
class _KbChunkedAssetImage extends ConsumerStatefulWidget {
  const _KbChunkedAssetImage({required this.kbId, required this.relPath});

  final KbId kbId;
  final String relPath;

  @override
  ConsumerState<_KbChunkedAssetImage> createState() =>
      _KbChunkedAssetImageState();
}

class _KbChunkedAssetImageState extends ConsumerState<_KbChunkedAssetImage> {
  Uint8List? _bytes;
  bool _loading = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void didUpdateWidget(covariant _KbChunkedAssetImage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.kbId != widget.kbId || oldWidget.relPath != widget.relPath) {
      _load();
    }
  }

  int _loadGeneration = 0;
  Future<void> _load() async {
    final generation = ++_loadGeneration;
    final notifier = ref.read(kbProvider.notifier);
    final owner = notifier.offlineCache.hostId;
    bool current() =>
        mounted &&
        generation == _loadGeneration &&
        owner == notifier.offlineCache.hostId;
    final warm = notifier.assetCache.peekMemoryByPath(
      widget.kbId,
      widget.relPath,
      hostId: owner,
    );
    if (warm != null) {
      if (mounted) {
        setState(() {
          _bytes = warm;
          _loading = false;
          _error = null;
        });
      }
      return;
    }
    if (mounted) {
      setState(() {
        _loading = true;
        _bytes = null;
        _error = null;
      });
    }
    try {
      final loaded = await notifier.fetchAssetBytes(
        kbId: widget.kbId,
        relPath: widget.relPath,
      );
      if (!current()) {
        return;
      }
      setState(() {
        _bytes = loaded?.bytes;
        _loading = false;
        _error = loaded == null ? '资源未缓存或不可用' : null;
      });
    } catch (err) {
      if (!current()) {
        return;
      }
      setState(() {
        _loading = false;
        _error = err.toString();
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    if (_bytes != null) {
      return ClipRRect(
        borderRadius: BorderRadius.circular(8),
        child: Image.memory(
          _bytes!,
          key: ValueKey<String>('kb-chunked-image-${widget.relPath}'),
          fit: BoxFit.contain,
          width: double.infinity,
          height: 180,
          errorBuilder: (_, _, _) =>
              _placeholder(colors, '图片解码失败 · ${widget.relPath}'),
        ),
      );
    }
    if (_loading) {
      return Container(
        height: 112,
        decoration: BoxDecoration(
          color: colors.codeInset,
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: colors.hairline, width: 0.5),
        ),
        alignment: Alignment.center,
        child: const SizedBox(
          width: 20,
          height: 20,
          child: CircularProgressIndicator(strokeWidth: 2),
        ),
      );
    }
    return _placeholder(colors, _error ?? widget.relPath);
  }

  Widget _placeholder(PigcodeColors colors, String message) {
    return Container(
      height: 112,
      decoration: BoxDecoration(
        color: colors.codeInset,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      padding: const EdgeInsets.all(12),
      alignment: Alignment.center,
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: <Widget>[
          Icon(Icons.image_outlined, size: 24, color: colors.textMuted),
          const SizedBox(height: 6),
          Text(
            message,
            maxLines: 2,
            overflow: TextOverflow.ellipsis,
            textAlign: TextAlign.center,
            style: TextStyle(fontSize: 11.5, color: colors.textSecondary),
          ),
        ],
      ),
    );
  }
}

class _KbTableCellEditorSheet extends StatefulWidget {
  const _KbTableCellEditorSheet({
    required this.row,
    required this.col,
    required this.initialValue,
  });

  final int row;
  final int col;
  final String initialValue;

  @override
  State<_KbTableCellEditorSheet> createState() =>
      _KbTableCellEditorSheetState();
}

class _KbTableCellEditorSheetState extends State<_KbTableCellEditorSheet> {
  late final TextEditingController _ctrl;

  @override
  void initState() {
    super.initState();
    _ctrl = TextEditingController(text: widget.initialValue);
  }

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: EdgeInsets.fromLTRB(
        16,
        14,
        16,
        MediaQuery.viewInsetsOf(context).bottom + 16,
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            '编辑单元格（第 ${widget.row + 1} 行，第 ${widget.col + 1} 列）',
            style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w600),
          ),
          const SizedBox(height: 10),
          TextField(
            key: const ValueKey<String>('kb-table-cell-input'),
            controller: _ctrl,
            autofocus: true,
            onSubmitted: (v) => Navigator.of(context).pop(v),
          ),
          const SizedBox(height: 12),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: <Widget>[
              TextButton(
                onPressed: () => Navigator.of(context).pop(),
                child: const Text('取消'),
              ),
              const SizedBox(width: 8),
              FilledButton(
                key: const ValueKey<String>('kb-table-cell-save'),
                onPressed: () => Navigator.of(context).pop(_ctrl.text),
                child: const Text('保存'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
