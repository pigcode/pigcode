import 'dart:async';
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  late FakeRpcTransport transport;
  late ProviderContainer container;
  late TerminalNotifier terminal;
  late List<RpcRequest> opens;
  late List<RpcRequest> closes;
  late List<TerminalResizeParams> resizes;
  late List<TerminalWriteParams> writes;
  late Map<String, Completer<void>> pending;

  RemoteTerminalState current() => container.read(terminalProvider);
  Future<void> flush() => Future<void>.delayed(Duration.zero);

  setUp(() async {
    final key = await testHostKeyPair();
    final hostId = await key.fingerprintHex();
    opens = [];
    closes = [];
    resizes = [];
    writes = [];
    pending = {};
    transport = FakeRpcTransport();
    transport.onRequest = (req, t) async {
      final gate = pending.remove(req.method);
      if (gate != null) {
        await gate.future;
      }
      switch (req.method) {
        case RpcMethods.hostStatus:
          t.respondSuccess(
            req.id,
            HostStatusResult(
              hostId: hostId,
              hostName: '终端主机',
              protocolVersion: 1,
              runtime: 'pigcode-host',
              activeRuns: 0,
              pendingRequests: 0,
              remoteTerminalEnabled: true,
            ).toJson(),
          );
        case RpcMethods.terminalOpen:
          opens.add(req);
          final p = TerminalOpenParams.fromJson(
            req.params! as Map<String, Object?>,
          );
          if (p.projectId == 'failed') {
            t.respondFailure(
              req.id,
              code: ErrorCode.notFound,
              message: '项目不可用',
            );
          } else {
            t.respondSuccess(
              req.id,
              TerminalOpenResult(
                sessionId: 'pty-${p.projectId}',
                projectId: p.projectId,
                cwdLabel: p.projectId,
                cols: p.cols,
                rows: p.rows,
              ).toJson(),
            );
          }
        case RpcMethods.terminalClose:
          closes.add(req);
          t.respondSuccess(
            req.id,
            const TerminalCloseResult(closed: true).toJson(),
          );
        case RpcMethods.terminalResize:
          final p = TerminalResizeParams.fromJson(
            req.params! as Map<String, Object?>,
          );
          resizes.add(p);
          t.respondSuccess(
            req.id,
            TerminalResizeResult(cols: p.cols, rows: p.rows).toJson(),
          );
        case RpcMethods.terminalWrite:
          writes.add(
            TerminalWriteParams.fromJson(req.params! as Map<String, Object?>),
          );
          t.respondSuccess(
            req.id,
            const TerminalWriteResult(accepted: true).toJson(),
          );
      }
    };

    container = ProviderContainer(
      overrides: [
        secureStoreProvider.overrideWithValue(InMemorySecureStore()),
        connectionDriverFactoryProvider.overrideWithValue(
          FakeHostConnectionDriverFactory(
            driverBuilder: (_) =>
                FakeHostConnectionDriver(transport: transport),
          ),
        ),
      ],
    );
    addTearDown(container.dispose);
    await container
        .read(hostProfilesProvider.notifier)
        .savePairedHost(
          hostId: hostId,
          hostName: '终端主机',
          hostPublicKey: key.publicKeyBase64Url,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'test',
        );
    await container.read(connectionProvider.notifier).connectToHost(hostId);
    terminal = container.read(terminalProvider.notifier);
  });

  Completer<void> hold(String method) => pending[method] = Completer<void>();

  test(
    'closing the previous page cannot unsubscribe a newly opened terminal',
    () async {
      final owner = Object();
      await terminal.openSession(projectId: 'old', owner: owner);
      final gate = hold(RpcMethods.terminalClose);
      final closing = terminal.closeSessionIfOwner(owner);
      await terminal.openSession(projectId: 'new', owner: Object());
      gate.complete();
      await closing;
      transport.deliverTerminalOutput(
        sessionId: 'pty-new',
        seq: 1,
        data: 'hello',
      );
      await flush();
      expect(current().sessionId, 'pty-new');
      expect(current().lastOutputSeq, 1);
    },
  );

  test('leaving during a project change cancels the waiting open', () async {
    final owner = Object();
    await terminal.openSession(projectId: 'old', owner: owner);
    final gate = hold(RpcMethods.terminalClose);
    final replacing = terminal.openSession(projectId: 'new', owner: owner);
    await terminal.closeSessionIfOwner(owner);
    gate.complete();
    await replacing;
    expect(current().status, RemoteTerminalStatus.idle);
    expect(opens, hasLength(1));
    expect(closes, hasLength(1));
  });

  test(
    'a stale open failure cannot clear output buffered by the next open',
    () async {
      final first = hold(RpcMethods.terminalOpen);
      final failed = terminal.openSession(projectId: 'failed');
      final second = hold(RpcMethods.terminalOpen);
      final active = terminal.openSession(projectId: 'new');
      transport.deliverTerminalOutput(sessionId: 'pty-new', seq: 1, data: 'hi');
      await flush();
      first.complete();
      await failed;
      transport.deliverTerminalOutput(sessionId: 'pty-new', seq: 2, data: '!');
      await flush();
      second.complete();
      await active;
      expect(current().lastOutputSeq, 2);
      expect(terminal.terminal.buffer.lines[0].getText(), contains('hi!'));
    },
  );

  test(
    'a late open is closed without touching the replacement session',
    () async {
      final gate = hold(RpcMethods.terminalOpen);
      final first = terminal.openSession(projectId: 'old');
      await terminal.openSession(projectId: 'new');
      gate.complete();
      await first;
      await flush();
      expect(current().sessionId, 'pty-new');
      expect(
        TerminalCloseParams.fromJson(
          closes.single.params! as Map<String, Object?>,
        ).sessionId,
        'pty-old',
      );
    },
  );

  test(
    'terminal geometry follows the latest layout during open and resize',
    () async {
      final gate = hold(RpcMethods.terminalOpen);
      final opening = terminal.openSession(
        projectId: 'new',
        cols: 80,
        rows: 30,
      );
      await terminal.resize(cols: 56, rows: 22);
      gate.complete();
      await opening;
      await flush();
      expect(current().cols, 56);
      expect(resizes.single.rows, 22);
      final resizeGate = hold(RpcMethods.terminalResize);
      final resizing = terminal.resize(cols: 60, rows: 18);
      await terminal.resize(cols: 70, rows: 16);
      resizeGate.complete();
      await resizing;
      expect(current().cols, 70);
      expect(current().rows, 16);
    },
  );

  test('popping a page stops the remaining chunks of a long paste', () async {
    await terminal.openSession(projectId: 'old');
    final gate = hold(RpcMethods.terminalWrite);
    final paste = terminal.writeRaw('中文' * 4000);
    await terminal.closeSession();
    gate.complete();
    await paste;
    expect(writes.length, 1);
  });

  test(
    'Unicode paste is byte bounded and typed input follows all chunks',
    () async {
      await terminal.openSession(projectId: 'new');
      final gate = hold(RpcMethods.terminalWrite);
      final text = '${'a' * 8191}🦀${'汉é' * 3000}';
      final paste = terminal.writeRaw(text);
      final nextKey = terminal.sendInput('!');
      gate.complete();
      await Future.wait([paste, nextKey]);
      expect(writes.last.data, '!');
      expect(writes.map((w) => w.data).join(), '$text!');
      for (final w in writes) {
        expect(utf8.encode(w.data).length, inInclusiveRange(1, 8192));
      }
    },
  );
}
