import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:xterm/xterm.dart';

import '../core/formatters.dart';
import 'providers.dart';

/// Lifecycle states for a Mobile remote PTY terminal session.
enum RemoteTerminalStatus {
  idle,
  opening,
  running,
  exited,
  disconnected,
  error,
}

/// Applies a sticky `CTRL` modifier to a single ASCII character when armed.
///
/// Maps `a..z` / `A..Z` to control characters `0x01..0x1a` (e.g. `c` -> `\x03`,
/// `d` -> `\x04`, `l` -> `\x0c`, `z` -> `\x1a`). Returns `null` if [data] is not
/// a modifiable single ASCII character.
String? applyStickyCtrlCharacter(String data) {
  if (data.length != 1) {
    return null;
  }
  final code = data.codeUnitAt(0);
  if (code >= 0x61 && code <= 0x7a) {
    return String.fromCharCode(code - 0x60);
  }
  if (code >= 0x41 && code <= 0x5a) {
    return String.fromCharCode(code - 0x40);
  }
  return switch (data) {
    '[' => '\x1b',
    '\\' => '\x1c',
    ']' => '\x1d',
    '^' => '\x1e',
    '_' => '\x1f',
    '@' || ' ' => '\x00',
    _ => null,
  };
}

/// Immutable state snapshot for the Mobile remote terminal session.
final class RemoteTerminalState {
  const RemoteTerminalState({
    this.status = RemoteTerminalStatus.idle,
    this.sessionId,
    this.projectId,
    this.worktreeId,
    this.cwdLabel,
    this.cols = 80,
    this.rows = 24,
    this.lastOutputSeq = 0,
    this.exitCode,
    this.ctrlArmed = false,
    this.errorMessage,
  });

  final RemoteTerminalStatus status;
  final String? sessionId;
  final ProjectId? projectId;
  final WorktreeId? worktreeId;
  final String? cwdLabel;
  final int cols;
  final int rows;
  final int lastOutputSeq;
  final int? exitCode;
  final bool ctrlArmed;
  final String? errorMessage;

  bool get isActive =>
      status == RemoteTerminalStatus.running && sessionId != null;

  RemoteTerminalState copyWith({
    RemoteTerminalStatus? status,
    String? sessionId,
    bool clearSessionId = false,
    ProjectId? projectId,
    WorktreeId? worktreeId,
    bool clearWorktreeId = false,
    String? cwdLabel,
    bool clearCwdLabel = false,
    int? cols,
    int? rows,
    int? lastOutputSeq,
    int? exitCode,
    bool clearExitCode = false,
    bool? ctrlArmed,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return RemoteTerminalState(
      status: status ?? this.status,
      sessionId: clearSessionId ? null : (sessionId ?? this.sessionId),
      projectId: projectId ?? this.projectId,
      worktreeId: clearWorktreeId ? null : (worktreeId ?? this.worktreeId),
      cwdLabel: clearCwdLabel ? null : (cwdLabel ?? this.cwdLabel),
      cols: cols ?? this.cols,
      rows: rows ?? this.rows,
      lastOutputSeq: lastOutputSeq ?? this.lastOutputSeq,
      exitCode: clearExitCode ? null : (exitCode ?? this.exitCode),
      ctrlArmed: ctrlArmed ?? this.ctrlArmed,
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Riverpod notifier managing a Mobile remote PTY session (`terminal.open`,
/// `terminal.write`, `terminal.resize`, `terminal.close`) coupled to an `xterm`
/// VT100/ANSI [Terminal] emulator.
final class TerminalNotifier extends Notifier<RemoteTerminalState> {
  static const int minCols = 20;
  static const int maxCols = 240;
  static const int minRows = 5;
  static const int maxRows = 100;
  static const int maxWriteChunkBytes = 8192;

  late final Terminal _terminal;
  StreamSubscription<HostNotification>? _eventsSub;
  PigcodeRpcClient? _boundRpc;
  Object? _activeOwner;
  int _openGeneration = 0;
  Future<void>? _pendingPaste;
  final List<TerminalOutputNotification> _earlyOutputBuffer =
      <TerminalOutputNotification>[];
  final List<TerminalExitNotification> _earlyExitBuffer =
      <TerminalExitNotification>[];
  bool _disposed = false;

  /// Live ANSI terminal emulator attached to `TerminalView`.
  Terminal get terminal => _terminal;

  @override
  RemoteTerminalState build() {
    _disposed = false;
    _terminal = Terminal(
      maxLines: 5000,
      onOutput: (data) {
        unawaited(sendInput(data));
      },
      onResize: (width, height, _, _) {
        // RenderTerminal invokes onResize synchronously during performLayout;
        // defer Riverpod state updates to a microtask outside the frame phase.
        Future<void>.microtask(() {
          if (!_disposed) {
            unawaited(resize(cols: width, rows: height));
          }
        });
      },
    );

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        unawaited(_closeRemoteBestEffort(state.sessionId, _boundRpc));
        _releaseSession();
        _activeOwner = null;
        clearScreen();
        state = const RemoteTerminalState();
        return;
      }
      if ((!next.isReady || previous?.rpcSessionId != next.rpcSessionId) &&
          (state.status == RemoteTerminalStatus.running ||
              state.status == RemoteTerminalStatus.opening)) {
        _releaseSession();
        _terminal.write('\r\n[主机连接已断开]\r\n');
        state = state.copyWith(
          status: RemoteTerminalStatus.disconnected,
          clearSessionId: true,
          ctrlArmed: false,
          errorMessage: '主机连接已断开，重连后可重新打开终端。',
        );
      }
    });

    ref.onDispose(() {
      _disposed = true;
      unawaited(_closeRemoteBestEffort(state.sessionId, _boundRpc));
      _releaseSession();
    });

    return const RemoteTerminalState();
  }

  // Retire the subscription before awaiting any RPC. A late close or open
  // must never touch the next page's subscription or early notifications.
  void _releaseSession() {
    _openGeneration += 1;
    _boundRpc = null;
    _pendingPaste = null;
    unawaited(_eventsSub?.cancel());
    _eventsSub = null;
    _earlyOutputBuffer.clear();
    _earlyExitBuffer.clear();
  }

  Future<void> _closeRemoteBestEffort(
    String? sessionId,
    PigcodeRpcClient? rpc,
  ) async {
    if (sessionId == null || rpc == null || rpc.isClosed) {
      return;
    }
    try {
      await rpc.terminalClose(TerminalCloseParams(sessionId: sessionId));
    } catch (_) {
      // Best-effort cleanup; Host also reaps PTYs on disconnect.
    }
  }

  /// Clamps requested dimensions to Host PTY limits (`20..240` × `5..100`).
  static ({int cols, int rows}) clampDimensions(int cols, int rows) {
    return (
      cols: cols.clamp(minCols, maxCols),
      rows: rows.clamp(minRows, maxRows),
    );
  }

  /// Opens a new remote PTY session scoped strictly to `(projectId, worktreeId)`.
  ///
  /// Pass a per-route [owner] token so an older popped [TerminalPage] cannot
  /// accidentally close a newer page's session during `pushReplacement` or fast
  /// pop/re-open transitions.
  Future<void> openSession({
    required ProjectId projectId,
    WorktreeId? worktreeId,
    int? cols,
    int? rows,
    Object? owner,
  }) async {
    if (_disposed) return;
    final previousSessionId = state.sessionId;
    final previousRpc = _boundRpc;
    _releaseSession();
    final generation = _openGeneration;
    _activeOwner = owner;
    final connection = ref.read(connectionProvider);
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (!connection.isReady || rpc == null || rpc.isClosed) {
      unawaited(_closeRemoteBestEffort(previousSessionId, previousRpc));
      state = state.copyWith(
        status: RemoteTerminalStatus.disconnected,
        projectId: projectId,
        worktreeId: worktreeId,
        clearWorktreeId: worktreeId == null,
        clearSessionId: true,
        errorMessage: '当前未连接到主机，无法打开远程终端。',
      );
      return;
    }

    final clamped = clampDimensions(
      cols ?? (_terminal.viewWidth > 0 ? _terminal.viewWidth : state.cols),
      rows ?? (_terminal.viewHeight > 0 ? _terminal.viewHeight : state.rows),
    );

    clearScreen();

    state = RemoteTerminalState(
      status: RemoteTerminalStatus.opening,
      projectId: projectId,
      worktreeId: worktreeId,
      cols: clamped.cols,
      rows: clamped.rows,
    );

    if (previousSessionId != null) {
      await _closeRemoteBestEffort(previousSessionId, previousRpc);
    }
    if (_disposed || generation != _openGeneration) return;
    _boundRpc = rpc;
    _eventsSub = rpc.events.listen((notification) {
      if (!_disposed && generation == _openGeneration) {
        _handleNotification(notification);
      }
    });
    try {
      final result = await rpc.terminalOpen(
        TerminalOpenParams(
          projectId: projectId,
          worktreeId: worktreeId,
          cols: state.cols,
          rows: state.rows,
        ),
      );
      if (_disposed || generation != _openGeneration) {
        unawaited(_closeRemoteBestEffort(result.sessionId, rpc));
        return;
      }
      final latestCols = state.cols;
      final latestRows = state.rows;
      state = state.copyWith(
        status: RemoteTerminalStatus.running,
        sessionId: result.sessionId,
        projectId: result.projectId,
        worktreeId: result.worktreeId,
        clearWorktreeId: result.worktreeId == null,
        cwdLabel: result.cwdLabel,
        cols: result.cols,
        rows: result.rows,
        lastOutputSeq: 0,
        clearExitCode: true,
        clearErrorMessage: true,
      );

      // Replay any output/exit notifications that arrived while terminal.open
      // was still awaiting its RPC response.
      final bufferedOut = List<TerminalOutputNotification>.of(
        _earlyOutputBuffer,
      );
      final bufferedExit = List<TerminalExitNotification>.of(_earlyExitBuffer);
      _earlyOutputBuffer.clear();
      _earlyExitBuffer.clear();
      for (final out in bufferedOut) {
        if (out.sessionId == result.sessionId) {
          _applyOutput(out);
        }
      }
      for (final exit in bufferedExit) {
        if (exit.sessionId == result.sessionId) {
          _applyExit(exit);
        }
      }
      if (generation == _openGeneration && state.isActive) {
        await resize(cols: latestCols, rows: latestRows);
      }
    } catch (err) {
      if (_disposed || generation != _openGeneration) {
        return;
      }
      _releaseSession();
      state = state.copyWith(
        status: RemoteTerminalStatus.error,
        clearSessionId: true,
        errorMessage: describeError(err),
      );
    }
  }

  /// Toggles sticky `CTRL` modifier for the next key press on Mobile.
  void toggleCtrl() {
    state = state.copyWith(ctrlArmed: !state.ctrlArmed);
  }

  /// Explicitly sets sticky `CTRL` armed state.
  void setCtrlArmed(bool armed) {
    if (state.ctrlArmed != armed) {
      state = state.copyWith(ctrlArmed: armed);
    }
  }

  /// Sends interactive user input, applying sticky `CTRL` when armed.
  Future<void> sendInput(String data) async {
    if (data.isEmpty) {
      return;
    }
    var payload = data;
    if (state.ctrlArmed) {
      final transformed = applyStickyCtrlCharacter(data);
      state = state.copyWith(ctrlArmed: false);
      if (transformed != null) {
        payload = transformed;
      }
    }
    await writeRaw(payload);
  }

  /// Sends a raw control or text sequence directly via `terminal.write` without
  /// re-applying sticky `CTRL` (also disarms `CTRL` if armed).
  Future<void> writeRaw(String data) async {
    if (_disposed) return;
    if (state.ctrlArmed) {
      state = state.copyWith(ctrlArmed: false);
    }
    final sessionId = state.sessionId;
    final rpc = _boundRpc;
    if (data.isEmpty ||
        sessionId == null ||
        rpc == null ||
        state.status != RemoteTerminalStatus.running) {
      return;
    }

    final generation = _openGeneration;
    // Short key presses can use the ordered transport directly. Only queue
    // behind a multi-part paste, so typing never lands between its chunks.
    final previous = _pendingPaste;
    final barrier = previous != null || data.length > maxWriteChunkBytes ~/ 3
        ? Completer<void>()
        : null;
    if (barrier != null) _pendingPaste = barrier.future;
    try {
      if (previous != null) await previous;
      for (final chunk in _chunkUtf8(data, maxWriteChunkBytes)) {
        if (_disposed || generation != _openGeneration || !state.isActive) {
          return;
        }
        await rpc.terminalWrite(
          TerminalWriteParams(sessionId: sessionId, data: chunk),
        );
      }
    } catch (err) {
      if (!_disposed && generation == _openGeneration && state.isActive) {
        state = state.copyWith(errorMessage: describeError(err));
      }
    } finally {
      if (barrier != null) {
        if (identical(_pendingPaste, barrier.future)) _pendingPaste = null;
        barrier.complete();
      }
    }
  }

  /// Resizes the active remote PTY via `terminal.resize`.
  Future<void> resize({required int cols, required int rows}) async {
    final clamped = clampDimensions(cols, rows);
    final sessionId = state.sessionId;
    final rpc = _boundRpc ?? ref.read(connectionProvider.notifier).rpcClient;
    if (clamped.cols == state.cols && clamped.rows == state.rows) {
      return;
    }
    state = state.copyWith(cols: clamped.cols, rows: clamped.rows);
    if (sessionId == null ||
        rpc == null ||
        state.status != RemoteTerminalStatus.running) {
      return;
    }
    try {
      // The locally clamped layout is authoritative. An older RPC response
      // can arrive after a newer layout or even a replacement PTY.
      await rpc.terminalResize(
        TerminalResizeParams(
          sessionId: sessionId,
          cols: clamped.cols,
          rows: clamped.rows,
        ),
      );
    } catch (_) {
      // Ignore transient resize errors if session is closing/exiting.
    }
  }

  /// Clears the local `xterm` display and scrollback buffer.
  void clearScreen() {
    _terminal.eraseDisplay();
    _terminal.buffer.clearScrollback();
    _terminal.setCursor(0, 0);
  }

  /// Restarts the terminal session in the current `(projectId, worktreeId)`.
  Future<void> restartSession() async {
    final projectId = state.projectId;
    if (projectId == null) {
      return;
    }
    await openSession(
      projectId: projectId,
      worktreeId: state.worktreeId,
      cols: state.cols,
      rows: state.rows,
      owner: _activeOwner,
    );
  }

  /// Closes the active remote PTY session only when [owner] still owns it.
  Future<void> closeSessionIfOwner(Object owner) async {
    if (!identical(_activeOwner, owner)) {
      return;
    }
    await closeSession();
  }

  /// Closes the active remote PTY session cleanly via `terminal.close`.
  Future<void> closeSession() async {
    if (_disposed) return;
    _activeOwner = null;
    final sessionId = state.sessionId;
    final rpc = _boundRpc;
    _releaseSession();
    state = state.copyWith(
      status: RemoteTerminalStatus.idle,
      clearSessionId: true,
      ctrlArmed: false,
    );
    await _closeRemoteBestEffort(sessionId, rpc);
  }

  void _handleNotification(HostNotification notification) {
    switch (notification) {
      case TerminalOutputHostNotification(:final params):
        if (state.status == RemoteTerminalStatus.opening) {
          _earlyOutputBuffer.add(params);
          return;
        }
        if (params.sessionId == state.sessionId) {
          _applyOutput(params);
        }
      case TerminalExitHostNotification(:final params):
        if (state.status == RemoteTerminalStatus.opening) {
          _earlyExitBuffer.add(params);
          return;
        }
        if (params.sessionId == state.sessionId) {
          _applyExit(params);
        }
      default:
        break;
    }
  }

  void _applyOutput(TerminalOutputNotification params) {
    if (params.seq <= state.lastOutputSeq) {
      return;
    }
    _terminal.write(params.data);
    if (!_disposed) {
      state = state.copyWith(lastOutputSeq: params.seq);
    }
  }

  void _applyExit(TerminalExitNotification params) {
    final codeSuffix = params.exitCode != null
        ? '（退出码 ${params.exitCode}）'
        : '';
    _terminal.write('\r\n[终端进程已退出$codeSuffix]\r\n');
    if (!_disposed) {
      state = state.copyWith(
        status: RemoteTerminalStatus.exited,
        clearSessionId: true,
        exitCode: params.exitCode,
        ctrlArmed: false,
      );
    }
  }

  static Iterable<String> _chunkUtf8(String text, int maxBytes) sync* {
    // A UTF-16 code unit needs at most three UTF-8 bytes. Count Unicode
    // scalars for longer pastes without allocating one byte array per rune.
    if (text.length <= maxBytes ~/ 3) {
      yield text;
      return;
    }
    var start = 0;
    var end = 0;
    var currentBytes = 0;
    for (final rune in text.runes) {
      final charBytes = switch (rune) {
        <= 0x7f => 1,
        <= 0x7ff => 2,
        <= 0xffff => 3,
        _ => 4,
      };
      if (currentBytes + charBytes > maxBytes) {
        yield text.substring(start, end);
        start = end;
        currentBytes = 0;
      }
      end += rune > 0xffff ? 2 : 1;
      currentBytes += charBytes;
    }
    if (end > start) yield text.substring(start, end);
  }
}

final NotifierProvider<TerminalNotifier, RemoteTerminalState> terminalProvider =
    NotifierProvider<TerminalNotifier, RemoteTerminalState>(
      TerminalNotifier.new,
    );
