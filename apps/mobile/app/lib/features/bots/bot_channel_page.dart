import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';

/// Mobile multi-Bot group channel conversation view.
///
/// Displays attributed messages from users, Bots (with handoff depth badges),
/// and system notices, plus `@mention` quick-insert chips for member Bots.
class BotChannelPage extends ConsumerStatefulWidget {
  const BotChannelPage({
    super.key,
    required this.hostId,
    required this.channelId,
  });

  final HostId hostId;
  final BotChannelId channelId;

  static bool _isWhitespaceChar(String ch) => ch.trim().isEmpty;

  static bool _isMentionLeadingBoundary(String? ch) {
    if (ch == null) {
      return true;
    }
    if (_isWhitespaceChar(ch)) {
      return true;
    }
    return const <String>{
      '(',
      '[',
      '{',
      ',',
      ';',
      ':',
      '*',
      '_',
      '"',
      '\'',
      '（',
      '【',
      '「',
      '《',
      '，',
      '：',
      '；',
      '、',
    }.contains(ch);
  }

  static bool _isMentionTrailingBoundary(String? ch) {
    if (ch == null) {
      return true;
    }
    if (_isWhitespaceChar(ch)) {
      return true;
    }
    return const <String>{
      ',',
      '.',
      ':',
      ';',
      '!',
      '?',
      ')',
      ']',
      '}',
      '*',
      '_',
      '"',
      '\'',
      '`',
      '，',
      '。',
      '：',
      '；',
      '！',
      '？',
      '、',
      '）',
      '】',
      '」',
      '》',
    }.contains(ch);
  }

  /// Mirrors Host `mask_code_and_quotes_for_mentions` (`bots/channels.rs`):
  /// replaces fenced code blocks (``` / ~~~), blockquote lines (`> ...`), and
  /// multi-backtick inline code spans with spaces of equal UTF-16 code-unit
  /// length so indices map 1-to-1 back onto [text].
  static String _maskCodeAndQuotes(String text) {
    final out = StringBuffer();
    String? activeFenceChar;
    var activeFenceLen = 0;

    var lineStart = 0;
    while (lineStart < text.length) {
      final nl = text.indexOf('\n', lineStart);
      final lineEnd = nl == -1 ? text.length : nl + 1;
      final line = text.substring(lineStart, lineEnd);
      lineStart = lineEnd;

      final trimmed = line.trimLeft();
      if (activeFenceChar != null) {
        var runLen = 0;
        while (runLen < trimmed.length && trimmed[runLen] == activeFenceChar) {
          runLen += 1;
        }
        if (runLen >= activeFenceLen &&
            trimmed.substring(runLen).trim().isEmpty) {
          activeFenceChar = null;
          activeFenceLen = 0;
        }
        out.write(' ' * line.length);
        continue;
      }
      if (trimmed.startsWith('```') || trimmed.startsWith('~~~')) {
        final fenceChar = trimmed[0];
        var runLen = 0;
        while (runLen < trimmed.length && trimmed[runLen] == fenceChar) {
          runLen += 1;
        }
        activeFenceChar = fenceChar;
        activeFenceLen = runLen;
        out.write(' ' * line.length);
        continue;
      }
      if (trimmed.startsWith('>')) {
        out.write(' ' * line.length);
        continue;
      }

      var i = 0;
      while (i < line.length) {
        if (line.codeUnitAt(i) == 0x60 /* ` */ ) {
          final tickStart = i;
          while (i < line.length && line.codeUnitAt(i) == 0x60) {
            i += 1;
          }
          final tickLen = i - tickStart;
          var search = i;
          int? closedEnd;
          while (search < line.length) {
            if (line.codeUnitAt(search) == 0x60) {
              final cStart = search;
              while (search < line.length && line.codeUnitAt(search) == 0x60) {
                search += 1;
              }
              if (search - cStart == tickLen) {
                closedEnd = search;
                break;
              }
            } else {
              search += 1;
            }
          }
          if (closedEnd != null) {
            out.write(' ' * (closedEnd - tickStart));
            i = closedEnd;
          } else {
            out.write(line.substring(tickStart, i));
          }
        } else {
          out.writeCharCode(line.codeUnitAt(i));
          i += 1;
        }
      }
    }
    return out.toString();
  }

  static List<(int, int)> _findMentionSpans(
    String text,
    String token, {
    Iterable<String> longerTokens = const <String>[],
  }) {
    if (token.isEmpty) {
      return const <(int, int)>[];
    }
    final masked = _maskCodeAndQuotes(text);
    final lowerMasked = masked.toLowerCase();
    final lowerToken = token.toLowerCase();
    final spans = <(int, int)>[];

    var searchFrom = 0;
    while (searchFrom < lowerMasked.length) {
      final idx = lowerMasked.indexOf(lowerToken, searchFrom);
      if (idx == -1) {
        break;
      }
      final end = idx + lowerToken.length;
      final prevCh = idx > 0 ? masked[idx - 1] : null;
      final nextCh = end < masked.length ? masked[end] : null;
      if (_isMentionLeadingBoundary(prevCh) &&
          _isMentionTrailingBoundary(nextCh)) {
        final shadowed = longerTokens.any((longer) {
          final lowerLonger = longer.toLowerCase();
          if (lowerLonger.length <= lowerToken.length ||
              !lowerLonger.startsWith(lowerToken) ||
              !lowerMasked.startsWith(lowerLonger, idx)) {
            return false;
          }
          final longerEnd = idx + lowerLonger.length;
          final longerNext = longerEnd < masked.length
              ? masked[longerEnd]
              : null;
          return _isMentionTrailingBoundary(longerNext);
        });
        if (!shadowed) {
          spans.add((idx, end));
        }
      }
      searchFrom = idx + 1;
    }
    return spans;
  }

  /// Returns `true` when [text] contains [token] at Host-aligned mention
  /// boundaries (`bots/channels.rs`: whitespace or ASCII/CJK punctuation,
  /// case-insensitive, masking fenced code blocks, inline code spans, and
  /// blockquotes, while rejecting emails, scoped packages like `@ops/pkg`,
  /// and longer overlapping mentions that terminate on a valid boundary).
  @visibleForTesting
  static bool containsMentionToken(
    String text,
    String token, {
    Iterable<String> longerTokens = const <String>[],
  }) {
    return _findMentionSpans(
      text,
      token,
      longerTokens: longerTokens,
    ).isNotEmpty;
  }

  /// Removes Host-aligned boundary-matched occurrences of [token] from
  /// [source], preserving code blocks, blockquotes, scoped packages
  /// (`@ops/pkg`), and valid longer overlapping mentions (`@ops-2`).
  @visibleForTesting
  static String removeMentionToken(
    String source,
    String token, {
    Iterable<String> longerTokens = const <String>[],
  }) {
    final spans = _findMentionSpans(source, token, longerTokens: longerTokens);
    if (spans.isEmpty) {
      return source;
    }
    final out = StringBuffer();
    var cursor = 0;
    for (final (start, end) in spans) {
      if (start < cursor) {
        continue;
      }
      var copyEnd = start;
      var nextCursor = end;
      final precededBySpace =
          start > cursor && source.codeUnitAt(start - 1) == 0x20;
      final precededByBoundary =
          start == 0 ||
          source.codeUnitAt(start - 1) == 0x20 ||
          source.codeUnitAt(start - 1) == 0x0A ||
          source.codeUnitAt(start - 1) == 0x09;
      final followedBySpace =
          nextCursor < source.length && source.codeUnitAt(nextCursor) == 0x20;
      final followedByLineEnd =
          nextCursor == source.length || source.codeUnitAt(nextCursor) == 0x0A;
      if (precededByBoundary && followedBySpace) {
        // Consume only the single space immediately after the mention so
        // indentation inside code blocks or surrounding prose is untouched.
        nextCursor += 1;
      } else if (precededBySpace && followedByLineEnd) {
        // Trailing mention (`hello @ops` or `check @ops\n...`): drop only the
        // single space directly preceding the mention.
        copyEnd -= 1;
      }
      out.write(source.substring(cursor, copyEnd));
      cursor = nextCursor;
    }
    out.write(source.substring(cursor));
    return out.toString();
  }

  @override
  ConsumerState<BotChannelPage> createState() => _BotChannelPageState();
}

class _BotChannelPageState extends ConsumerState<BotChannelPage> {
  final TextEditingController _inputController = TextEditingController();
  final ScrollController _scrollController = ScrollController();
  final Set<BotId> _selectedMentionBotIds = <BotId>{};
  String? _lastRenderedMessageId;
  int _lastRenderedMessageCount = 0;
  bool _hasAutoScrolledInitial = false;
  bool _initialHistoryLoaded = false;
  bool _isPreservingPrependScroll = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_loadHistoryForCurrentHost);
  }

  Future<void> _loadHistoryForCurrentHost() async {
    if (!mounted) {
      return;
    }
    final conn = ref.read(connectionProvider);
    if (conn.activeHostId != widget.hostId || !conn.isReady) {
      return;
    }
    final loaded = await ref
        .read(botsProvider.notifier)
        .loadChannelMessages(widget.channelId);
    if (!mounted || !loaded) {
      return;
    }
    // Mark initial history loaded ONLY AFTER a successful load's rebuild frame
    // completes so `build()` still sees `!_initialHistoryLoaded` and anchors to
    // the bottom when older history is prepended ahead of a pre-cached tail.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) {
        _initialHistoryLoaded = true;
      }
    });
  }

  void _scrollToBottom({bool animate = true}) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_scrollController.hasClients) {
        return;
      }
      final target = _scrollController.position.maxScrollExtent;
      if (animate) {
        unawaited(
          _scrollController.animateTo(
            target,
            duration: const Duration(milliseconds: 180),
            curve: Curves.easeOut,
          ),
        );
      } else {
        _scrollController.jumpTo(target);
      }
    });
  }

  static List<String> _allMemberTokens(List<BotSummary> memberBots) {
    final tokens = <String>[];
    for (final bot in memberBots) {
      if (bot.slug.isNotEmpty) {
        tokens.add('@${bot.slug}');
      }
      if (bot.name.isNotEmpty) {
        tokens.add('@${bot.name}');
      }
    }
    return tokens;
  }

  void _syncMentionsWithInput(String text, List<BotSummary> memberBots) {
    if (_selectedMentionBotIds.isEmpty) {
      return;
    }
    final allTokens = _allMemberTokens(memberBots);
    _selectedMentionBotIds.removeWhere((botId) {
      for (final bot in memberBots) {
        if (bot.id == botId) {
          final slugToken = bot.slug.isNotEmpty ? '@${bot.slug}' : '';
          final nameToken = '@${bot.name}';
          final matchesSlug =
              slugToken.isNotEmpty &&
              BotChannelPage.containsMentionToken(
                text,
                slugToken,
                longerTokens: allTokens,
              );
          final matchesName = BotChannelPage.containsMentionToken(
            text,
            nameToken,
            longerTokens: allTokens,
          );
          return !matchesSlug && !matchesName;
        }
      }
      return true;
    });
  }

  @override
  void dispose() {
    _inputController.dispose();
    _scrollController.dispose();
    super.dispose();
  }

  void _toggleMention(BotSummary bot, List<BotSummary> memberBots) {
    final mentionToken = '@${bot.slug.isNotEmpty ? bot.slug : bot.name}';
    final allTokens = _allMemberTokens(memberBots);
    setState(() {
      if (_selectedMentionBotIds.contains(bot.id)) {
        _selectedMentionBotIds.remove(bot.id);
        var next = BotChannelPage.removeMentionToken(
          _inputController.text,
          mentionToken,
          longerTokens: allTokens,
        );
        if (bot.slug.isNotEmpty) {
          next = BotChannelPage.removeMentionToken(
            next,
            '@${bot.name}',
            longerTokens: allTokens,
          );
        }
        _inputController.value = TextEditingValue(
          text: next,
          selection: TextSelection.collapsed(offset: next.length),
        );
      } else {
        _selectedMentionBotIds.add(bot.id);
        final current = _inputController.text;
        if (!BotChannelPage.containsMentionToken(
          current,
          mentionToken,
          longerTokens: allTokens,
        )) {
          final prefix = current.isEmpty || current.endsWith(' ') ? '' : ' ';
          final next = '$current$prefix$mentionToken ';
          _inputController.value = TextEditingValue(
            text: next,
            selection: TextSelection.collapsed(offset: next.length),
          );
        }
      }
    });
  }

  Future<void> _loadOlderHistory() async {
    if (!mounted) {
      return;
    }
    final oldMax = _scrollController.hasClients
        ? _scrollController.position.maxScrollExtent
        : 0.0;
    final oldPixels = _scrollController.hasClients
        ? _scrollController.position.pixels
        : 0.0;
    _isPreservingPrependScroll = true;
    final loaded = await ref
        .read(botsProvider.notifier)
        .loadOlderChannelMessages(widget.channelId);
    if (!mounted) {
      _isPreservingPrependScroll = false;
      return;
    }
    if (loaded) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        _isPreservingPrependScroll = false;
        if (!mounted || !_scrollController.hasClients) {
          return;
        }
        final newMax = _scrollController.position.maxScrollExtent;
        final delta = newMax - oldMax;
        if (delta > 0) {
          final target = (oldPixels + delta).clamp(
            0.0,
            _scrollController.position.maxScrollExtent,
          );
          _scrollController.jumpTo(target);
        }
      });
    } else {
      _isPreservingPrependScroll = false;
    }
  }

  /// Computes which member Bots will receive the current input text before
  /// sending (`explicit` mentions + text `@mentions`, falling back to the
  /// channel's default coordinator or record-only).
  ({List<BotSummary> recipients, bool isDefaultCoordinator})
  _previewRecipients(BotChannelSummary channel, List<BotSummary> memberBots) {
    final text = _inputController.text.trim();
    final allTokens = _allMemberTokens(memberBots);
    final seen = <BotId>{};
    final matched = <BotSummary>[];
    for (final botId in _selectedMentionBotIds) {
      for (final bot in memberBots) {
        if (bot.id == botId && seen.add(bot.id)) {
          matched.add(bot);
        }
      }
    }
    if (text.isNotEmpty) {
      for (final bot in memberBots) {
        if (seen.contains(bot.id)) {
          continue;
        }
        final slugToken = bot.slug.isNotEmpty ? '@${bot.slug}' : '';
        final nameToken = '@${bot.name}';
        final hitSlug =
            slugToken.isNotEmpty &&
            BotChannelPage.containsMentionToken(
              text,
              slugToken,
              longerTokens: allTokens,
            );
        final hitName = BotChannelPage.containsMentionToken(
          text,
          nameToken,
          longerTokens: allTokens,
        );
        if (hitSlug || hitName) {
          seen.add(bot.id);
          matched.add(bot);
        }
      }
    }
    if (matched.isNotEmpty) {
      return (recipients: matched, isDefaultCoordinator: false);
    }
    final defaultId = channel.defaultBotId;
    if (defaultId != null) {
      for (final bot in memberBots) {
        if (bot.id == defaultId) {
          return (recipients: <BotSummary>[bot], isDefaultCoordinator: true);
        }
      }
    }
    return (recipients: const <BotSummary>[], isDefaultCoordinator: false);
  }

  static Set<String> _duplicateNames(List<BotSummary> memberBots) {
    final counts = <String, int>{};
    for (final bot in memberBots) {
      final key = bot.name.trim().toLowerCase();
      counts[key] = (counts[key] ?? 0) + 1;
    }
    return <String>{
      for (final entry in counts.entries)
        if (entry.value > 1) entry.key,
    };
  }

  Future<void> _send() async {
    final trimmed = _inputController.text.trim();
    if (trimmed.isEmpty) {
      return;
    }
    final mentions = _selectedMentionBotIds.toList(growable: false);
    final result = await ref
        .read(botsProvider.notifier)
        .sendChannelMessage(
          channelId: widget.channelId,
          text: trimmed,
          explicitMentionBotIds: mentions,
        );
    if (result != null && mounted) {
      _inputController.clear();
      setState(_selectedMentionBotIds.clear);
      if (result.skippedReasons.isNotEmpty) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            key: const ValueKey<String>('bot-channel-skipped-snackbar'),
            content: Text('部分 Bot 未触发回复：${result.skippedReasons.join('；')}'),
          ),
        );
      }
      _scrollToBottom(animate: true);
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (next.activeHostId == widget.hostId &&
          next.isReady &&
          (previous == null ||
              !previous.isReady ||
              previous.activeHostId != widget.hostId ||
              previous.rpcSessionId != next.rpcSessionId)) {
        unawaited(_loadHistoryForCurrentHost());
      }
    });
    final connection = ref.watch(connectionProvider);
    final botsState = ref.watch(botsProvider);
    final now = ref.watch(clockProvider)();
    final c = PigcodeColors.of(context);
    final sameHost = connection.activeHostId == widget.hostId;
    final channel = sameHost ? botsState.findChannel(widget.channelId) : null;

    if (channel == null) {
      return Scaffold(
        backgroundColor: c.canvas,
        appBar: AppBar(title: const Text('群聊频道')),
        body: Center(
          child: Text(
            sameHost ? '该群聊频道不存在或已被删除' : '主机已切换，请返回收件箱',
            style: TextStyle(fontSize: 14, color: c.textSecondary),
          ),
        ),
      );
    }

    final messages = botsState.channelMessages(channel.id);
    final hasMoreOlder = botsState.channelHasMore(channel.id);
    final isLoading = botsState.isLoadingChannel(channel.id);
    final isLoadingOlder = botsState.isLoadingOlderChannel(channel.id);
    final isSending = botsState.isSendingChannel(channel.id);
    final activeDispatches = botsState.activeChannelDispatches(channel.id);
    final memberBots = <BotSummary>[
      for (final botId in channel.memberBotIds) ?botsState.findBot(botId),
    ];
    final duplicateNames = _duplicateNames(memberBots);
    final recipientPreview = _previewRecipients(channel, memberBots);

    final lastMessageId = messages.isEmpty ? null : messages.last.id;
    final messageCount = messages.length;
    if (messages.isNotEmpty && !_hasAutoScrolledInitial) {
      _hasAutoScrolledInitial = true;
      _lastRenderedMessageId = lastMessageId;
      _lastRenderedMessageCount = messageCount;
      _scrollToBottom(animate: false);
    } else if (_isPreservingPrependScroll) {
      _lastRenderedMessageId = lastMessageId;
      _lastRenderedMessageCount = messageCount;
    } else if (lastMessageId != null &&
        lastMessageId != _lastRenderedMessageId) {
      final nearBottom =
          !_scrollController.hasClients ||
          (_scrollController.position.maxScrollExtent -
                  _scrollController.position.pixels) <
              120;
      _lastRenderedMessageId = lastMessageId;
      _lastRenderedMessageCount = messageCount;
      if (nearBottom) {
        _scrollToBottom(animate: true);
      }
    } else if (lastMessageId != null &&
        messageCount > _lastRenderedMessageCount) {
      final atBottomBeforePrepend =
          !_initialHistoryLoaded ||
          !_scrollController.hasClients ||
          (_scrollController.position.maxScrollExtent -
                  _scrollController.position.pixels) <
              120;
      _lastRenderedMessageCount = messageCount;
      if (atBottomBeforePrepend) {
        _scrollToBottom(animate: false);
      }
    } else if (lastMessageId == null) {
      _lastRenderedMessageId = null;
      _lastRenderedMessageCount = 0;
    } else {
      _lastRenderedMessageCount = messageCount;
    }

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Text(
              '#${channel.name}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                fontSize: 16,
                fontWeight: FontWeight.w600,
                color: c.textPrimary,
              ),
            ),
            Text(
              channel.topic.trim().isNotEmpty
                  ? '${channel.memberBotIds.length} 个 Bot · ${channel.topic.trim()}'
                  : '${channel.memberBotIds.length} 个 Bot 成员',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 11.5, color: c.textMuted),
            ),
          ],
        ),
        actions: <Widget>[
          IconButton(
            key: const ValueKey<String>('bot-channel-refresh-button'),
            tooltip: '刷新消息',
            visualDensity: VisualDensity.compact,
            onPressed: (!connection.isReady || isLoading)
                ? null
                : () {
                    unawaited(
                      ref
                          .read(botsProvider.notifier)
                          .loadChannelMessages(channel.id),
                    );
                  },
            icon: Icon(
              Icons.refresh_rounded,
              size: 20,
              color: (!connection.isReady || isLoading)
                  ? c.textMuted
                  : c.textSecondary,
            ),
          ),
          const SizedBox(width: 4),
        ],
      ),
      body: Column(
        children: <Widget>[
          const PigcodeHairline(),
          if (botsState.estop.engaged)
            Container(
              key: const ValueKey<String>('bot-channel-estop-banner'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 9),
              decoration: BoxDecoration(
                color: c.dangerTint,
                border: Border(
                  bottom: BorderSide(color: c.dangerBorder, width: 0.5),
                ),
              ),
              child: Row(
                children: <Widget>[
                  Icon(Icons.warning_amber_rounded, size: 16, color: c.danger),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      botsState.estop.reason?.trim().isNotEmpty == true
                          ? '全局急停已开启（${botsState.estop.reason!.trim()}），频道内 Bot 将不会自动回复'
                          : '全局急停已开启，频道内 Bot 将不会自动回复',
                      style: TextStyle(fontSize: 12.5, color: c.danger),
                    ),
                  ),
                ],
              ),
            ),
          if (!connection.isReady)
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              decoration: BoxDecoration(
                color: c.field,
                border: Border(
                  bottom: BorderSide(color: c.hairline, width: 0.5),
                ),
              ),
              child: Text(
                '主机离线 · 当前仅可查看已缓存消息',
                style: TextStyle(fontSize: 12, color: c.textSecondary),
              ),
            ),
          if (botsState.errorMessage != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 10, 16, 0),
              child: Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 8,
                ),
                decoration: BoxDecoration(
                  color: c.dangerTint,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: c.dangerBorder, width: 0.5),
                ),
                child: Row(
                  children: <Widget>[
                    Icon(
                      Icons.error_outline_rounded,
                      size: 16,
                      color: c.danger,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        botsState.errorMessage!,
                        style: TextStyle(fontSize: 12.5, color: c.danger),
                      ),
                    ),
                    GestureDetector(
                      onTap: () => ref.read(botsProvider.notifier).clearError(),
                      child: Padding(
                        padding: const EdgeInsets.all(4),
                        child: Icon(
                          Icons.close_rounded,
                          size: 16,
                          color: c.danger,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          Expanded(
            child: RefreshIndicator(
              color: c.primaryBg,
              backgroundColor: c.elevated,
              onRefresh: () => ref
                  .read(botsProvider.notifier)
                  .loadChannelMessages(channel.id),
              child: messages.isEmpty
                  ? ListView(
                      physics: const AlwaysScrollableScrollPhysics(),
                      children: <Widget>[
                        const SizedBox(height: 80),
                        if (isLoading)
                          Center(
                            child: SizedBox(
                              width: 22,
                              height: 22,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: c.textSecondary,
                              ),
                            ),
                          )
                        else
                          Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 28),
                            child: Text(
                              '频道内暂无消息，输入内容并 @ 指定 Bot 开始协同讨论。',
                              textAlign: TextAlign.center,
                              style: TextStyle(
                                fontSize: 13.5,
                                height: 1.5,
                                color: c.textMuted,
                              ),
                            ),
                          ),
                      ],
                    )
                  : ListView.builder(
                      controller: _scrollController,
                      physics: const AlwaysScrollableScrollPhysics(),
                      padding: const EdgeInsets.fromLTRB(16, 14, 16, 18),
                      itemCount: messages.length + (hasMoreOlder ? 1 : 0),
                      itemBuilder: (context, index) {
                        if (hasMoreOlder && index == 0) {
                          return Padding(
                            padding: const EdgeInsets.only(bottom: 12),
                            child: Center(
                              child: OutlinedButton.icon(
                                key: const ValueKey<String>(
                                  'bot-channel-load-older-button',
                                ),
                                style: OutlinedButton.styleFrom(
                                  foregroundColor: c.textPrimary,
                                  side: BorderSide(
                                    color: c.controlBorder,
                                    width: 0.6,
                                  ),
                                  minimumSize: const Size(0, 32),
                                  padding: const EdgeInsets.symmetric(
                                    horizontal: 12,
                                    vertical: 4,
                                  ),
                                ),
                                onPressed:
                                    (!connection.isReady || isLoadingOlder)
                                    ? null
                                    : () {
                                        unawaited(_loadOlderHistory());
                                      },
                                icon: isLoadingOlder
                                    ? SizedBox(
                                        width: 12,
                                        height: 12,
                                        child: CircularProgressIndicator(
                                          strokeWidth: 1.6,
                                          color: c.textSecondary,
                                        ),
                                      )
                                    : const Icon(
                                        Icons.history_rounded,
                                        size: 15,
                                      ),
                                label: Text(
                                  isLoadingOlder ? '正在加载更早消息…' : '加载更早消息',
                                  style: const TextStyle(fontSize: 12),
                                ),
                              ),
                            ),
                          );
                        }
                        final msg = messages[hasMoreOlder ? index - 1 : index];
                        final bot = msg.authorBotId != null
                            ? botsState.findBot(msg.authorBotId!)
                            : null;
                        final isRetrying = botsState.isRetryingChannelMessage(
                          channel.id,
                          msg.id,
                        );
                        return _ChannelMessageTile(
                          key: ValueKey<String>('bot-channel-msg-${msg.id}'),
                          message: msg,
                          bot: bot,
                          now: now,
                          canRetry: connection.isReady && !isRetrying,
                          onRetryDispatch: (dispatch) {
                            unawaited(
                              ref
                                  .read(botsProvider.notifier)
                                  .retryChannelDispatch(
                                    channelId: channel.id,
                                    messageId: msg.id,
                                    botId: dispatch.botId,
                                  ),
                            );
                          },
                        );
                      },
                    ),
            ),
          ),
          if (activeDispatches.isNotEmpty)
            Container(
              key: const ValueKey<String>('bot-channel-working-strip'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
              decoration: BoxDecoration(
                color: c.field,
                border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
              ),
              child: Row(
                children: <Widget>[
                  SizedBox(
                    width: 12,
                    height: 12,
                    child: CircularProgressIndicator(
                      strokeWidth: 1.6,
                      color: c.textSecondary,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      activeDispatches
                          .map(
                            (d) =>
                                '${d.botName}（${d.status == BotChannelDispatchStatus.running ? '处理中' : '排队中'}）',
                          )
                          .join(' · '),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ),
                ],
              ),
            ),
          const PigcodeHairline(),
          SafeArea(
            top: false,
            child: Container(
              color: c.canvas,
              padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  if (memberBots.isNotEmpty) ...<Widget>[
                    SingleChildScrollView(
                      scrollDirection: Axis.horizontal,
                      child: Row(
                        children: <Widget>[
                          for (
                            var i = 0;
                            i < memberBots.length;
                            i++
                          ) ...<Widget>[
                            if (i > 0) const SizedBox(width: 6),
                            Builder(
                              builder: (context) {
                                final bot = memberBots[i];
                                final selected = _selectedMentionBotIds
                                    .contains(bot.id);
                                final chipEnabled =
                                    connection.isReady && !isSending;
                                final isDup = duplicateNames.contains(
                                  bot.name.trim().toLowerCase(),
                                );
                                final displayLabel =
                                    isDup && bot.slug.isNotEmpty
                                    ? '@${bot.name} (@${bot.slug})'
                                    : '@${bot.name}';
                                return InkWell(
                                  key: ValueKey<String>(
                                    'bot-channel-mention-${bot.id}',
                                  ),
                                  borderRadius: BorderRadius.circular(999),
                                  onTap: chipEnabled
                                      ? () => _toggleMention(bot, memberBots)
                                      : null,
                                  child: Opacity(
                                    opacity: chipEnabled ? 1.0 : 0.48,
                                    child: Container(
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 10,
                                        vertical: 5,
                                      ),
                                      decoration: BoxDecoration(
                                        color: selected ? c.selected : c.field,
                                        borderRadius: BorderRadius.circular(
                                          999,
                                        ),
                                        border: Border.all(
                                          color: selected
                                              ? c.focusBorder
                                              : c.hairline,
                                          width: 0.6,
                                        ),
                                      ),
                                      alignment: Alignment.center,
                                      child: Text(
                                        bot.paused
                                            ? '$displayLabel（已暂停）'
                                            : displayLabel,
                                        style: TextStyle(
                                          fontSize: 12,
                                          fontWeight: FontWeight.w500,
                                          color: selected
                                              ? c.textPrimary
                                              : c.textSecondary,
                                        ),
                                      ),
                                    ),
                                  ),
                                );
                              },
                            ),
                          ],
                        ],
                      ),
                    ),
                    const SizedBox(height: 6),
                  ],
                  Padding(
                    padding: const EdgeInsets.only(bottom: 6),
                    child: Text(
                      key: const ValueKey<String>(
                        'bot-channel-recipient-preview',
                      ),
                      recipientPreview.recipients.isEmpty
                          ? '接收者预览：仅记录到频道，不会自动触发 Bot 回复'
                          : recipientPreview.isDefaultCoordinator
                          ? '接收者预览：默认由协调者处理（${recipientPreview.recipients.map((b) => '@${b.name}').join('、')}）'
                          : '接收者预览：将发送给 ${recipientPreview.recipients.map((b) => duplicateNames.contains(b.name.trim().toLowerCase()) && b.slug.isNotEmpty ? '@${b.name} (@${b.slug})' : '@${b.name}').join('、')}',
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 11.5, color: c.textMuted),
                    ),
                  ),
                  Row(
                    crossAxisAlignment: CrossAxisAlignment.end,
                    children: <Widget>[
                      Expanded(
                        child: TextField(
                          key: const ValueKey<String>('bot-channel-input'),
                          controller: _inputController,
                          enabled: connection.isReady && !isSending,
                          minLines: 1,
                          maxLines: 4,
                          onChanged: (value) => setState(() {
                            _syncMentionsWithInput(value, memberBots);
                          }),
                          onSubmitted: (_) {
                            unawaited(_send());
                          },
                          style: TextStyle(fontSize: 14, color: c.textPrimary),
                          decoration: const InputDecoration(
                            isDense: true,
                            hintText: '在频道中发言，使用 @ 触发指定 Bot…',
                            contentPadding: EdgeInsets.symmetric(
                              horizontal: 12,
                              vertical: 10,
                            ),
                          ),
                        ),
                      ),
                      const SizedBox(width: 8),
                      FilledButton(
                        key: const ValueKey<String>('bot-channel-send-button'),
                        style: FilledButton.styleFrom(
                          minimumSize: const Size(0, 38),
                          padding: const EdgeInsets.symmetric(
                            horizontal: 14,
                            vertical: 8,
                          ),
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        ),
                        onPressed:
                            (connection.isReady &&
                                !isSending &&
                                _inputController.text.trim().isNotEmpty)
                            ? () {
                                unawaited(_send());
                              }
                            : null,
                        child: Text(isSending ? '发送中' : '发送'),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _ChannelMessageTile extends StatelessWidget {
  const _ChannelMessageTile({
    super.key,
    required this.message,
    required this.bot,
    required this.now,
    required this.canRetry,
    required this.onRetryDispatch,
  });

  final BotChannelMessage message;
  final BotSummary? bot;
  final DateTime now;
  final bool canRetry;
  final ValueChanged<BotChannelDispatch> onRetryDispatch;

  static String _dispatchStatusLabel(BotChannelDispatchStatus status) {
    return switch (status) {
      BotChannelDispatchStatus.queued => '排队中',
      BotChannelDispatchStatus.running => '处理中',
      BotChannelDispatchStatus.completed => '已完成',
      BotChannelDispatchStatus.failed => '失败',
      BotChannelDispatchStatus.skipped => '已跳过',
      BotChannelDispatchStatus.interrupted => '已中断',
      BotChannelDispatchStatus.unknown => '未知',
    };
  }

  static bool _isRetryable(BotChannelDispatchStatus status) {
    return status == BotChannelDispatchStatus.failed ||
        status == BotChannelDispatchStatus.skipped ||
        status == BotChannelDispatchStatus.interrupted;
  }

  Widget _buildDispatchChips(BuildContext context, PigcodeColors c) {
    if (message.dispatches.isEmpty) {
      return const SizedBox.shrink();
    }
    return Padding(
      padding: const EdgeInsets.only(top: 6),
      child: Wrap(
        spacing: 6,
        runSpacing: 6,
        alignment: WrapAlignment.end,
        children: <Widget>[
          for (final dispatch in message.dispatches)
            Builder(
              builder: (context) {
                final isError =
                    dispatch.status == BotChannelDispatchStatus.failed ||
                    dispatch.status == BotChannelDispatchStatus.interrupted;
                final isSkipped =
                    dispatch.status == BotChannelDispatchStatus.skipped;
                final isDone =
                    dispatch.status == BotChannelDispatchStatus.completed;
                final bg = isError
                    ? c.dangerTint
                    : isSkipped
                    ? c.warningTint
                    : isDone
                    ? c.successTint
                    : c.field;
                final fg = isError
                    ? c.danger
                    : isSkipped
                    ? c.warning
                    : isDone
                    ? c.success
                    : c.textSecondary;
                final border = isError
                    ? c.dangerBorder
                    : isSkipped
                    ? c.warningBorder
                    : c.hairline;
                final reason = dispatch.reason?.trim();
                final label =
                    '${dispatch.botName} · ${_dispatchStatusLabel(dispatch.status)}'
                    '${reason != null && reason.isNotEmpty ? '（$reason）' : ''}';
                return Container(
                  key: ValueKey<String>(
                    'bot-channel-dispatch-${message.id}-${dispatch.botId}',
                  ),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 4,
                  ),
                  decoration: BoxDecoration(
                    color: bg,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: border, width: 0.5),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Flexible(
                        child: Text(
                          label,
                          style: TextStyle(fontSize: 11.5, color: fg),
                        ),
                      ),
                      if (_isRetryable(dispatch.status)) ...<Widget>[
                        const SizedBox(width: 6),
                        GestureDetector(
                          key: ValueKey<String>(
                            'bot-channel-retry-${message.id}-${dispatch.botId}',
                          ),
                          onTap: canRetry
                              ? () => onRetryDispatch(dispatch)
                              : null,
                          child: Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: c.canvas,
                              borderRadius: BorderRadius.circular(999),
                              border: Border.all(
                                color: c.controlBorder,
                                width: 0.5,
                              ),
                            ),
                            child: Text(
                              '重试',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w500,
                                color: canRetry ? c.textPrimary : c.textMuted,
                              ),
                            ),
                          ),
                        ),
                      ],
                    ],
                  ),
                );
              },
            ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final timeLabel = formatRelativeTimestamp(message.createdAt, now: now);

    if (message.authorKind == BotChannelAuthorKind.system) {
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 8),
        child: Center(
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
            decoration: BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(999),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            child: Text(
              message.text,
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 11.5, color: c.textSecondary),
            ),
          ),
        ),
      );
    }

    if (message.authorKind == BotChannelAuthorKind.user) {
      return Padding(
        padding: const EdgeInsets.only(bottom: 12, left: 40),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.end,
          children: <Widget>[
            Text(
              '你 · $timeLabel',
              style: TextStyle(fontSize: 11, color: c.textMuted),
            ),
            const SizedBox(height: 4),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
              decoration: BoxDecoration(
                color: c.field,
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: c.controlBorder, width: 0.5),
              ),
              child: Text(
                message.text,
                style: TextStyle(
                  fontSize: 14,
                  height: 1.45,
                  color: c.textPrimary,
                ),
              ),
            ),
            _buildDispatchChips(context, c),
          ],
        ),
      );
    }

    final emoji = bot?.avatar.emoji?.trim();
    return Padding(
      padding: const EdgeInsets.only(bottom: 14, right: 20),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              if (emoji != null && emoji.isNotEmpty) ...<Widget>[
                Text(emoji, style: const TextStyle(fontSize: 13)),
                const SizedBox(width: 5),
              ] else ...<Widget>[
                PigcodeStatusDot(color: c.textPrimary, size: 6),
                const SizedBox(width: 6),
              ],
              Flexible(
                child: Text(
                  message.authorName,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              if (message.handoffDepth >= 2) ...<Widget>[
                const SizedBox(width: 6),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 1,
                  ),
                  decoration: BoxDecoration(
                    color: c.field,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: c.hairline, width: 0.5),
                  ),
                  child: Text(
                    '接力 #${message.handoffDepth - 1}',
                    style: TextStyle(fontSize: 10.5, color: c.textSecondary),
                  ),
                ),
              ],
              const SizedBox(width: 6),
              Text(
                timeLabel,
                style: TextStyle(fontSize: 11, color: c.textMuted),
              ),
            ],
          ),
          const SizedBox(height: 5),
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            decoration: BoxDecoration(
              color: c.elevated,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            child: SelectableText(
              message.text,
              style: TextStyle(fontSize: 14, height: 1.48, color: c.textBody),
            ),
          ),
        ],
      ),
    );
  }
}
