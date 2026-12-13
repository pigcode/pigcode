import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:test/test.dart';

/// Server-side adapter wrapping an upgraded `dart:io` [WebSocket] as a [BinaryFrameChannel].
final class _ServerBinaryChannel implements BinaryFrameChannel {
  _ServerBinaryChannel(this._socket, this.channel) {
    _sub = _socket.listen(
      (dynamic data) {
        if (data is List<int> && !_incoming.isClosed) {
          _incoming.add(data is Uint8List ? data : Uint8List.fromList(data));
        }
      },
      onError: (Object err, StackTrace st) {
        if (!_incoming.isClosed) {
          _incoming.addError(err, st);
          unawaited(_incoming.close());
        }
        if (!_done.isCompleted) {
          _done.complete();
        }
      },
      onDone: () {
        _closed = true;
        if (!_incoming.isClosed) {
          unawaited(_incoming.close());
        }
        if (!_done.isCompleted) {
          _done.complete();
        }
      },
    );
  }

  final WebSocket _socket;
  @override
  final TransportChannel channel;
  final StreamController<Uint8List> _incoming = StreamController<Uint8List>();
  final Completer<void> _done = Completer<void>();
  late final StreamSubscription<dynamic> _sub;
  bool _closed = false;

  @override
  Stream<Uint8List> get incoming => _incoming.stream;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> get done => _done.future;

  @override
  void send(Uint8List frame) {
    if (!_closed) {
      _socket.add(frame);
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    await _sub.cancel();
    try {
      await _socket.close(code ?? WebSocketStatus.normalClosure, reason);
    } catch (_) {}
    if (!_incoming.isClosed) {
      await _incoming.close();
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

/// Configurable mock Host + Relay v1 server built on `dart:io` [HttpServer] and [WebSocketTransformer].
final class _MockHostAndRelayServer {
  _MockHostAndRelayServer._({
    required this.server,
    required this.hostKeyPair,
    required this.hostId,
    required this.relayToken,
  });

  final HttpServer server;
  final NoiseStaticKeyPair hostKeyPair;
  final HostId hostId;
  final String relayToken;

  int lanConnections = 0;
  int relayPeerConnections = 0;

  Duration lanAcceptDelay = Duration.zero;
  Duration relayAcceptDelay = Duration.zero;
  bool hostOnlineOnRelay = true;
  bool relayBusy = false;
  bool revokeDevices = false;
  bool incompatibleVersion = false;
  bool rejectPairing = false;
  bool approvePairingAutomatically = true;

  String? expectedPairingSecret;
  String? lastObservedVerificationCode;
  NoiseMsg0Payload? lastMsg0Payload;
  List<String> welcomeLanAddresses = const <String>[];

  Completer<void>? manualApprovalGate;
  Completer<void>? peerAdmissionGate;
  final peerRequested = Completer<void>();
  final peerClosed = Completer<void>();
  final List<WebSocket> _activeWatchers = <WebSocket>[];
  final List<NoiseFramedSession> _activeHostSessions = <NoiseFramedSession>[];
  RelayHostStatusState watcherState = RelayHostStatusState.online;
  int? watcherLastOnlineAt = 1700000000000;

  String get relayWsUrl =>
      'ws://127.0.0.1:${server.port}${RelayConstants.wsPath}';
  String get lanWsUrl => 'ws://127.0.0.1:${server.port}/ws';
  String get redirectUrl => 'ws://127.0.0.1:${server.port}/redirect';

  static Future<_MockHostAndRelayServer> start({
    NoiseStaticKeyPair? hostKeyPair,
    String relayToken = 'test-relay-token-123',
  }) async {
    final kp = hostKeyPair ?? await NoiseStaticKeyPair.generate();
    final hostId = await kp.fingerprintHex();
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    final mock = _MockHostAndRelayServer._(
      server: server,
      hostKeyPair: kp,
      hostId: hostId,
      relayToken: relayToken,
    );
    unawaited(mock._serve());
    return mock;
  }

  void pushWatcherStatus(RelayHostStatusState nextState, {int? lastOnlineAt}) {
    watcherState = nextState;
    watcherLastOnlineAt = lastOnlineAt;
    final frame = RelayControlFrameStatus(
      hostId: hostId,
      state: nextState,
      lastOnlineAt: lastOnlineAt,
    );
    final encoded = jsonEncode(frame.toJson());
    for (final ws in _activeWatchers.toList()) {
      try {
        ws.add(encoded);
      } catch (_) {}
    }
  }

  Future<void> _serve() async {
    await for (final req in server) {
      if (req.uri.path == RelayConstants.healthPath) {
        req.response
          ..statusCode = HttpStatus.ok
          ..headers.contentType = ContentType.json
          ..write(
            jsonEncode(
              const RelayHealthResponse(
                status: 'ok',
                version: RelayConstants.protocolVersion,
              ).toJson(),
            ),
          );
        await req.response.close();
        continue;
      }

      if (req.uri.path == '/redirect') {
        req.response
          ..statusCode = HttpStatus.found
          ..headers.set(HttpHeaders.locationHeader, RelayConstants.wsPath);
        await req.response.close();
        continue;
      }

      if (req.uri.path == RelayConstants.wsPath) {
        unawaited(_handleRelayUpgrade(req));
        continue;
      }

      if (req.uri.path == '/ws') {
        unawaited(_handleLanUpgrade(req));
        continue;
      }

      req.response.statusCode = HttpStatus.notFound;
      await req.response.close();
    }
  }

  Future<void> _handleRelayUpgrade(HttpRequest req) async {
    if (relayAcceptDelay > Duration.zero) {
      await Future<void>.delayed(relayAcceptDelay);
    }
    final WebSocket ws;
    try {
      ws = await WebSocketTransformer.upgrade(req);
    } catch (_) {
      return;
    }

    final firstCompleter = Completer<RelayControlFrame>();
    final binaryChannel = StreamController<Uint8List>();
    var peerAdmitted = false;

    late final StreamSubscription<dynamic> sub;
    sub = ws.listen(
      (dynamic data) {
        if (!peerAdmitted) {
          if (firstCompleter.isCompleted) {
            return;
          }
          if (data is String) {
            final map = jsonDecode(data) as Map<String, Object?>;
            final frame = RelayControlFrame.fromJson(map);
            if (frame is RelayControlFramePeer &&
                frame.version == RelayConstants.protocolVersion &&
                frame.token == relayToken &&
                frame.hostId == hostId &&
                hostOnlineOnRelay &&
                !relayBusy) {
              peerAdmitted = true;
            }
            firstCompleter.complete(frame);
          }
          return;
        }
        if (data is List<int> && !binaryChannel.isClosed) {
          binaryChannel.add(
            data is Uint8List ? data : Uint8List.fromList(data),
          );
        }
      },
      onDone: () {
        _activeWatchers.remove(ws);
        if (peerAdmitted && !peerClosed.isCompleted) {
          peerClosed.complete();
        }
        if (!firstCompleter.isCompleted) {
          firstCompleter.completeError(StateError('closed'));
        }
        if (!binaryChannel.isClosed) {
          unawaited(binaryChannel.close());
        }
      },
      onError: (_) {
        _activeWatchers.remove(ws);
        if (!binaryChannel.isClosed) {
          unawaited(binaryChannel.close());
        }
      },
    );

    final RelayControlFrame init;
    try {
      init = await firstCompleter.future.timeout(const Duration(seconds: 5));
    } catch (_) {
      await sub.cancel();
      await ws.close();
      return;
    }

    switch (init) {
      case RelayControlFrameProbe(:final version, :final token):
        final status = version != RelayConstants.protocolVersion
            ? RelayProbeStatus.incompatible
            : token != relayToken
            ? RelayProbeStatus.tokenRejected
            : RelayProbeStatus.ok;
        ws.add(
          jsonEncode(
            RelayControlFrameProbeResult(
              version: RelayConstants.protocolVersion,
              status: status,
            ).toJson(),
          ),
        );
        await ws.close();
        await sub.cancel();

      case RelayControlFrameWatch(:final version, :final token):
        if (version != RelayConstants.protocolVersion) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.incompatible,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        if (token != relayToken) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.tokenRejected,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        if (relayBusy) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.busy,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        _activeWatchers.add(ws);
        ws.add(
          jsonEncode(
            RelayControlFrameStatus(
              hostId: hostId,
              state: watcherState,
              lastOnlineAt: watcherLastOnlineAt,
            ).toJson(),
          ),
        );

      case RelayControlFramePeer(:final version, :final token, :final hostId):
        relayPeerConnections += 1;
        if (!peerRequested.isCompleted) peerRequested.complete();
        await peerAdmissionGate?.future;
        if (version != RelayConstants.protocolVersion) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.incompatible,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        if (token != relayToken) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.tokenRejected,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        if (!hostOnlineOnRelay || hostId != this.hostId) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.offline,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        if (relayBusy) {
          ws.add(
            jsonEncode(
              const RelayControlFrameResult(
                version: RelayConstants.protocolVersion,
                status: RelayResultStatus.busy,
              ).toJson(),
            ),
          );
          await ws.close();
          await sub.cancel();
          return;
        }
        ws.add(
          jsonEncode(
            const RelayControlFrameResult(
              version: RelayConstants.protocolVersion,
              status: RelayResultStatus.ok,
            ).toJson(),
          ),
        );
        final adapted = _RelayForwardedHostChannel(
          ws: ws,
          incoming: binaryChannel.stream,
          onClose: () async {
            await sub.cancel();
            if (!binaryChannel.isClosed) {
              await binaryChannel.close();
            }
          },
        );
        await _runHostNoiseSession(adapted);

      default:
        await ws.close();
        await sub.cancel();
    }
  }

  Future<void> _handleLanUpgrade(HttpRequest req) async {
    lanConnections += 1;
    if (lanAcceptDelay > Duration.zero) {
      await Future<void>.delayed(lanAcceptDelay);
    }
    final WebSocket ws;
    try {
      ws = await WebSocketTransformer.upgrade(req);
    } catch (_) {
      return;
    }
    final channel = _ServerBinaryChannel(ws, TransportChannel.lan);
    await _runHostNoiseSession(channel);
  }

  Future<void> _runHostNoiseSession(BinaryFrameChannel channel) async {
    NoiseFramedSession? session;
    try {
      var isRevoked = false;
      final (framed, msg0Bytes) = await NoiseFramedSession.handshakeResponder(
        channel: channel,
        localKeyPair: hostKeyPair,
        role: DeviceRole.mobile,
        buildMsg1Payload: (msg0Raw, remoteStatic) {
          final parsed = NoiseMsg0Payload.fromJson(
            jsonDecode(utf8.decode(msg0Raw)) as Map<String, Object?>,
          );
          lastMsg0Payload = parsed;
          if (parsed is NoiseMsg0PayloadDeviceConnect && revokeDevices) {
            isRevoked = true;
            return utf8.encode(
              jsonEncode(const NoiseMsg1PayloadDeviceRevoked().toJson()),
            );
          }
          return const <int>[];
        },
      );
      session = framed;
      _activeHostSessions.add(session);
      lastObservedVerificationCode = session.verificationCode;

      if (isRevoked) {
        await Future<void>.delayed(const Duration(milliseconds: 20));
        await session.close();
        return;
      }

      final msg0 = NoiseMsg0Payload.fromJson(
        jsonDecode(utf8.decode(msg0Bytes)) as Map<String, Object?>,
      );

      // Pairing / updateRelay stages: proof -> approval
      if (msg0 is NoiseMsg0PayloadDevicePair ||
          msg0 is NoiseMsg0PayloadDeviceUpdateRelay) {
        if (channel.channel == TransportChannel.lan) {
          await session.sendJson(
            const HandshakeControlFrameDeviceRejected(
              reason: 'mobile LAN pairing forbidden',
            ).toJson(),
          );
          await session.close();
          return;
        }
        final secret = switch (msg0) {
          NoiseMsg0PayloadDevicePair(:final secret) => secret,
          NoiseMsg0PayloadDeviceUpdateRelay(:final secret) => secret,
          _ => '',
        };
        if (expectedPairingSecret != null && secret != expectedPairingSecret) {
          await session.sendJson(
            const HandshakeControlFrameDeviceRejected(
              reason: 'secret mismatch',
            ).toJson(),
          );
          await session.close();
          return;
        }

        final confirm = await session.nextHandshakeControlFrame(
          timeout: const Duration(seconds: 5),
        );
        if (confirm is! HandshakeControlFrameDeviceConfirm) {
          await session.close();
          return;
        }
        await session.sendJson(
          const HandshakeControlFrameDeviceCheck().toJson(),
        );

        final gate = manualApprovalGate;
        if (gate != null && !approvePairingAutomatically) {
          await gate.future;
        }

        if (rejectPairing) {
          await session.sendJson(
            const HandshakeControlFrameDeviceRejected(
              reason: 'user declined verification code',
            ).toJson(),
          );
          await session.close();
          return;
        }

        await session.sendJson(
          HandshakeControlFrameDeviceApproved(
            hostId: hostId,
            hostName: 'Test MacBook Pro',
            relayRevision: 'rev-test-1',
          ).toJson(),
        );
      }

      // Stage 4: session.hello -> session.welcome / session.incompatible
      final hello = await session.nextHandshakeControlFrame(
        timeout: const Duration(seconds: 5),
      );
      if (hello is! HandshakeControlFrameSessionHello) {
        await session.close();
        return;
      }

      if (incompatibleVersion) {
        await session.sendJson(
          const HandshakeControlFrameSessionIncompatible(
            minVersion: 2,
            maxVersion: 3,
          ).toJson(),
        );
        await session.close();
        return;
      }

      final deviceId = await session.remoteStatic.fingerprintHex();
      await session.sendJson(
        HandshakeControlFrameSessionWelcome(
          version: ProtocolConstants.protocolVersion,
          hostId: hostId,
          hostName: 'Test MacBook Pro',
          deviceId: deviceId,
          runtime: 'test-mock',
          role: hello.role,
          capabilities: const <String>['status'],
          lanAddresses: welcomeLanAddresses,
          extensions: const <String, Object?>{},
        ).toJson(),
      );

      // Stage 5: ready — echo JSON-RPC requests with channel metadata.
      while (!session.isClosed) {
        final Uint8List incoming;
        try {
          incoming = await session.nextMessage();
        } catch (_) {
          break;
        }
        final decoded =
            jsonDecode(utf8.decode(incoming)) as Map<String, Object?>;
        final rpc = RpcMessage.fromJson(decoded);
        if (rpc is RpcRequest) {
          if (rpc.method == RpcMethods.hostStatus) {
            await session.sendJson(
              RpcSuccess(
                id: rpc.id,
                result: HostStatusResult(
                  hostId: hostId,
                  hostName: 'Test MacBook Pro',
                  deviceId: deviceId,
                  runtime: channel.channel.wireValue,
                  protocolVersion: 1,
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              ).toJson(),
            );
          } else {
            await session.sendJson(
              RpcSuccess(
                id: rpc.id,
                result: <String, Object?>{
                  'channel': channel.channel.wireValue,
                  'params': rpc.params,
                },
              ).toJson(),
            );
          }
        }
      }
    } catch (_) {
      // Connection closed or rejected during test.
    } finally {
      if (session != null) {
        _activeHostSessions.remove(session);
        await session.close();
      }
    }
  }

  Future<void> disconnectActiveHostSessions() async {
    for (final s in _activeHostSessions.toList()) {
      await s.close();
    }
    _activeHostSessions.clear();
  }

  Future<void> revokeActiveHostSessions() async {
    for (final s in _activeHostSessions.toList()) {
      await s.sendJson(const HandshakeControlFrameDeviceRevoked().toJson());
      await s.close();
    }
    _activeHostSessions.clear();
  }

  Future<void> close() async {
    for (final s in _activeHostSessions.toList()) {
      await s.close();
    }
    for (final w in _activeWatchers.toList()) {
      try {
        await w.close();
      } catch (_) {}
    }
    await server.close(force: true);
  }
}

final class _RelayForwardedHostChannel implements BinaryFrameChannel {
  _RelayForwardedHostChannel({
    required this._ws,
    required this.incoming,
    required this._onClose,
  });

  final WebSocket _ws;
  @override
  final Stream<Uint8List> incoming;
  final Future<void> Function() _onClose;
  final Completer<void> _done = Completer<void>();
  bool _closed = false;

  @override
  TransportChannel get channel => TransportChannel.relay;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> get done => _done.future;

  @override
  void send(Uint8List frame) {
    if (!_closed) {
      _ws.add(frame);
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    await _onClose();
    try {
      await _ws.close(code ?? WebSocketStatus.normalClosure, reason);
    } catch (_) {}
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

void main() {
  group('Relay URL security validation & RelayClient', () {
    test(
      'normalizes wss:// URLs and enforces loopback/security restrictions',
      () {
        expect(
          normalizeRelayUrlString('wss://relay.example.com'),
          equals('wss://relay.example.com/ws/v1/connect'),
        );
        expect(
          normalizeRelayUrlString('wss://relay.example.com/'),
          equals('wss://relay.example.com/ws/v1/connect'),
        );
        expect(
          normalizeRelayUrlString('wss://relay.example.com/custom/ws'),
          equals('wss://relay.example.com/custom/ws'),
        );
        expect(
          () => normalizeRelayUrl('ws://127.0.0.1:18765'),
          throwsA(
            isA<RelayUrlException>().having(
              (e) => e.code,
              'code',
              RelayUrlErrorCode.insecureScheme,
            ),
          ),
        );
        expect(
          normalizeRelayUrlString(
            'ws://127.0.0.1:18765',
            allowInsecureLoopback: true,
          ),
          equals('ws://127.0.0.1:18765/ws/v1/connect'),
        );
        expect(
          () => normalizeRelayUrl(
            'ws://relay.example.com',
            allowInsecureLoopback: true,
          ),
          throwsA(
            isA<RelayUrlException>().having(
              (e) => e.code,
              'code',
              RelayUrlErrorCode.insecureScheme,
            ),
          ),
        );
        expect(
          () => normalizeRelayUrl(
            'wss://user:pass@relay.example.com/ws/v1/connect',
          ),
          throwsA(
            isA<RelayUrlException>().having(
              (e) => e.code,
              'code',
              RelayUrlErrorCode.userinfoForbidden,
            ),
          ),
        );
        expect(
          () => normalizeRelayUrl('wss://relay.example.com/ws/v1/connect?a=1'),
          throwsA(
            isA<RelayUrlException>().having(
              (e) => e.code,
              'code',
              RelayUrlErrorCode.queryForbidden,
            ),
          ),
        );
        expect(
          () => normalizeRelayUrl('wss://relay.example.com/ws/v1/connect#frag'),
          throwsA(
            isA<RelayUrlException>().having(
              (e) => e.code,
              'code',
              RelayUrlErrorCode.fragmentForbidden,
            ),
          ),
        );
      },
    );

    test(
      'RelayClient probe, healthz, redirect rejection, and watchHostStatus work end-to-end',
      () async {
        final server = await _MockHostAndRelayServer.start();
        addTearDown(server.close);

        final client = RelayClient(allowInsecureLoopback: true);

        final health = await client.checkHealth(relayUrl: server.relayWsUrl);
        expect(health.status, equals('ok'));
        expect(health.version, equals(1));

        expect(
          await client.probe(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
          ),
          equals(RelayProbeStatus.ok),
        );
        expect(
          await client.probe(
            relayUrl: server.relayWsUrl,
            relayToken: 'wrong-token',
          ),
          equals(RelayProbeStatus.tokenRejected),
        );

        // HTTP 302 redirect must be rejected strictly.
        await expectLater(
          client.probe(
            relayUrl: server.redirectUrl,
            relayToken: server.relayToken,
          ),
          throwsA(
            isA<RelayException>().having(
              (e) => e.code,
              'code',
              RelayErrorCode.redirectForbidden,
            ),
          ),
        );

        // Watch host status transitions live.
        final watcher = await client.watchHostStatus(
          relayUrl: server.relayWsUrl,
          relayToken: server.relayToken,
          hostId: server.hostId,
        );
        addTearDown(watcher.close);

        expect(
          watcher.initialStatus.state,
          equals(RelayHostStatusState.online),
        );
        expect(watcher.currentStatus.hostId, equals(server.hostId));

        final updates = <RelayHostStatusUpdate>[];
        final sub = watcher.updates.listen(updates.add);
        addTearDown(sub.cancel);

        server.pushWatcherStatus(
          RelayHostStatusState.sleeping,
          lastOnlineAt: 1700000005000,
        );
        server.pushWatcherStatus(
          RelayHostStatusState.offline,
          lastOnlineAt: 1700000009000,
        );

        await Future<void>.delayed(const Duration(milliseconds: 50));
        expect(updates, hasLength(2));
        expect(updates[0].state, equals(RelayHostStatusState.sleeping));
        expect(updates[1].state, equals(RelayHostStatusState.offline));
        expect(
          watcher.currentStatus.state,
          equals(RelayHostStatusState.offline),
        );

        // Busy relay rejects new watchers with relayBusy.
        server.relayBusy = true;
        await expectLater(
          client.watchHostStatus(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostId: server.hostId,
          ),
          throwsA(
            isA<RelayException>().having(
              (e) => e.code,
              'code',
              RelayErrorCode.relayBusy,
            ),
          ),
        );
      },
    );
  });

  group(
    'SecureLink five-stage pairing, 220ms LAN race, fallback, hot switch & lifecycle',
    () {
      test(
        'invalid pairing data and verification codes stay out of diagnostics',
        () {
          const marker = 'placeholder-not-for-diagnostics';
          for (final raw in [
            '{"relayToken":"$marker",',
            '{"type":"$marker"}',
          ]) {
            expect(
              () => parseMobilePairPayloadJson(raw),
              throwsA(
                isA<SecureLinkException>()
                    .having(
                      (e) => e.code,
                      'code',
                      SecureLinkErrorCode.invalidPairingPayload,
                    )
                    .having(
                      (e) => e.toString(),
                      'diagnostic',
                      isNot(contains(marker)),
                    ),
              ),
            );
          }
          const state = SecureLinkState(
            status: SecureLinkStatus.awaitingApproval,
            verificationCode: '842917',
          );
          expect(state.toString(), isNot(contains('842917')));
        },
      );

      for (final update in [false, true]) {
        test(
          'close releases pending ${update ? 'relay update' : 'pairing'} before approval',
          () async {
            final server = await _MockHostAndRelayServer.start();
            addTearDown(server.close);
            final gate = Completer<void>();
            server
              ..approvePairingAutomatically = false
              ..manualApprovalGate = gate;
            addTearDown(gate.complete);
            final link = SecureLink(
              localKeyPair: await NoiseStaticKeyPair.generate(),
              relayClient: RelayClient(allowInsecureLoopback: true),
            );
            addTearDown(link.close);
            final payload = MobilePairPayload(
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
              hostKey: server.hostKeyPair.publicKeyBase64Url,
              hostName: 'Test Host',
              secret: encodeBase64Url32(Uint8List(32)),
              expiresAt: DateTime.now().millisecondsSinceEpoch + 60000,
            );
            final waiting = link.states.firstWhere(
              (state) => state.status == SecureLinkStatus.awaitingApproval,
            );
            final start = update ? link.updateRelayMobile : link.pairMobile;
            final attempt = start(
              payload: payload,
              deviceName: 'Test phone',
              platform: DevicePlatform.ios,
            );
            final result = expectLater(
              attempt.timeout(const Duration(seconds: 5)),
              throwsA(
                isA<SecureLinkException>().having(
                  (e) => e.code,
                  'code',
                  SecureLinkErrorCode.closed,
                ),
              ),
            );
            await waiting.timeout(const Duration(seconds: 3));
            await expectLater(
              start(
                payload: payload,
                deviceName: 'Duplicate',
                platform: DevicePlatform.ios,
              ),
              throwsA(
                isA<SecureLinkException>().having(
                  (e) => e.code,
                  'code',
                  SecureLinkErrorCode.invalidState,
                ),
              ),
            );
            expect(server.relayPeerConnections, 1);
            await link.close('cancelled');
            // No host response or expiry is needed to release the pairing slot.
            await server.peerClosed.future.timeout(const Duration(seconds: 2));
            await result.timeout(const Duration(seconds: 2));
            expect(link.state.status, SecureLinkStatus.disconnected);
            expect(link.state.verificationCode, isNull);
          },
        );
      }

      test('late relay admission cannot revive a cancelled pairing', () async {
        final server = await _MockHostAndRelayServer.start();
        addTearDown(server.close);
        final gate = Completer<void>();
        server.peerAdmissionGate = gate;
        addTearDown(() {
          if (!gate.isCompleted) gate.complete();
        });
        final link = SecureLink(
          localKeyPair: await NoiseStaticKeyPair.generate(),
          relayClient: RelayClient(allowInsecureLoopback: true),
        );
        addTearDown(link.close);
        final attempt = link.pairMobile(
          payload: MobilePairPayload(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostKey: server.hostKeyPair.publicKeyBase64Url,
            hostName: 'Test Host',
            secret: encodeBase64Url32(Uint8List(32)),
            expiresAt: DateTime.now().millisecondsSinceEpoch + 60000,
          ),
          deviceName: 'Test phone',
          platform: DevicePlatform.ios,
        );
        final result = expectLater(
          attempt.timeout(const Duration(seconds: 5)),
          throwsA(
            isA<SecureLinkException>().having(
              (e) => e.code,
              'code',
              SecureLinkErrorCode.closed,
            ),
          ),
        );
        await server.peerRequested.future.timeout(const Duration(seconds: 2));
        await link.close('cancelled');
        gate.complete();
        await result;
        await server.peerClosed.future.timeout(const Duration(seconds: 2));
        expect(server.lastMsg0Payload, isNull);
        expect(link.state.status, SecureLinkStatus.disconnected);
      });

      test('close before listening to relay data always completes', () async {
        final server = await _MockHostAndRelayServer.start();
        addTearDown(server.close);
        final peer = await RelayClient(allowInsecureLoopback: true).connectPeer(
          relayUrl: server.relayWsUrl,
          relayToken: server.relayToken,
          hostId: server.hostId,
        );
        await peer.close().timeout(const Duration(seconds: 2));
        await peer.done.timeout(const Duration(seconds: 2));
        await server.peerClosed.future.timeout(const Duration(seconds: 2));
      });

      test(
        'five-stage Mobile pairing strictly uses Relay, exposes 6-digit code, and transfers >64KiB RPC',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final secret = encodeBase64Url32(
            Uint8List.fromList(List<int>.filled(32, 9)),
          );
          server
            ..expectedPairingSecret = secret
            ..welcomeLanAddresses = <String>[server.lanWsUrl]
            ..approvePairingAutomatically = false
            ..manualApprovalGate = Completer<void>();

          final mobileKeys = await NoiseStaticKeyPair.generate();
          final link = SecureLink(
            localKeyPair: mobileKeys,
            role: DeviceRole.mobile,
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          final seenStates = <SecureLinkState>[];
          final awaitingCompleter = Completer<String>();
          final sub = link.states.listen((state) {
            seenStates.add(state);
            if (state.status == SecureLinkStatus.awaitingApproval &&
                !awaitingCompleter.isCompleted) {
              awaitingCompleter.complete(state.verificationCode ?? '');
            }
          });
          addTearDown(sub.cancel);

          final payload = MobilePairPayload(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostKey: server.hostKeyPair.publicKeyBase64Url,
            hostName: 'Test MacBook Pro',
            secret: secret,
            expiresAt: DateTime.now().millisecondsSinceEpoch + 60000,
          );

          // Verify JSON parsing & validation helper works cleanly.
          final parsedPayload = parseMobilePairPayloadJson(
            jsonEncode(payload.toJson()),
            nowMs: DateTime.now().millisecondsSinceEpoch,
            allowInsecureLoopback: true,
          );
          expect(parsedPayload, equals(payload));

          String? callbackCode;
          final pairFuture = link.pairMobile(
            payload: payload,
            deviceName: 'iPhone 16 Pro',
            platform: DevicePlatform.ios,
            onVerificationCode: (code) => callbackCode = code,
          );

          final observedCode = await awaitingCompleter.future.timeout(
            const Duration(seconds: 5),
          );
          expect(RegExp(r'^\d{6}$').hasMatch(observedCode), isTrue);
          expect(callbackCode, equals(observedCode));
          expect(observedCode, equals(server.lastObservedVerificationCode));

          // Approve pairing on the Host side.
          server.manualApprovalGate!.complete();
          final welcome = await pairFuture;

          expect(welcome.hostId, equals(server.hostId));
          expect(welcome.lanAddresses, equals(<String>[server.lanWsUrl]));
          expect(link.state.status, equals(SecureLinkStatus.ready));
          expect(link.state.activeChannel, equals(TransportChannel.relay));
          expect(link.state.approval?.relayRevision, equals('rev-test-1'));

          // Mobile first-time pairing MUST NEVER touch LAN!
          expect(server.lanConnections, equals(0));
          expect(server.relayPeerConnections, equals(1));
          expect(server.lastMsg0Payload, isA<NoiseMsg0PayloadDevicePair>());

          // Verify full five-stage progression was emitted.
          await Future<void>.delayed(Duration.zero);
          final stages = seenStates.map((s) => s.handshakeStage).toList();
          expect(
            stages,
            containsAllInOrder(<HandshakeStage>[
              HandshakeStage.handshake,
              HandshakeStage.proof,
              HandshakeStage.approval,
              HandshakeStage.hello,
              HandshakeStage.ready,
            ]),
          );

          // Verify bidirectional >65519 B fragmented JSON-RPC roundtrip over the paired SecureLink!
          final rpc = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc.close(closeTransport: false));
          final bigBlob = 'P' * 80000;
          final echo = await rpc.call(
            'test.largeEcho',
            params: <String, Object?>{'blob': bigBlob},
          );
          expect(
            (echo! as Map<String, Object?>)['params'],
            equals(<String, Object?>{'blob': bigBlob}),
          );
        },
      );

      test(
        'Mobile updateRelayMobile uses device.updateRelay strictly over Relay and rejects invalid payloads',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final secret = encodeBase64Url32(
            Uint8List.fromList(List<int>.filled(32, 3)),
          );
          server.expectedPairingSecret = secret;
          final mobileKeys = await NoiseStaticKeyPair.generate();
          final link = SecureLink(
            localKeyPair: mobileKeys,
            role: DeviceRole.mobile,
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          // Reject expired payload.
          final expired = MobilePairPayload(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostKey: server.hostKeyPair.publicKeyBase64Url,
            hostName: 'Test MacBook Pro',
            secret: secret,
            expiresAt: 1000,
          );
          await expectLater(
            link.pairMobile(
              payload: expired,
              deviceName: 'Pixel 9',
              platform: DevicePlatform.android,
              nowMs: 2000,
            ),
            throwsA(
              isA<SecureLinkException>().having(
                (e) => e.code,
                'code',
                SecureLinkErrorCode.expiredPairingPayload,
              ),
            ),
          );

          // Reject desktop platform on mobile role.
          final valid = MobilePairPayload(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostKey: server.hostKeyPair.publicKeyBase64Url,
            hostName: 'Test MacBook Pro',
            secret: secret,
            expiresAt: DateTime.now().millisecondsSinceEpoch + 60000,
          );
          await expectLater(
            link.updateRelayMobile(
              payload: valid,
              deviceName: 'Mac',
              platform: DevicePlatform.macos,
            ),
            throwsA(
              isA<SecureLinkException>().having(
                (e) => e.code,
                'code',
                SecureLinkErrorCode.rolePlatformMismatch,
              ),
            ),
          );

          // Valid updateRelayMobile succeeds strictly over Relay.
          final welcome = await link.updateRelayMobile(
            payload: valid,
            deviceName: 'Pixel 9',
            platform: DevicePlatform.android,
          );
          expect(welcome.hostId, equals(server.hostId));
          expect(server.lanConnections, equals(0));
          expect(
            server.lastMsg0Payload,
            isA<NoiseMsg0PayloadDeviceUpdateRelay>(),
          );
        },
      );

      test(
        'Host pairing rejection transitions SecureLink to disconnected with rejected error',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);
          server.rejectPairing = true;

          final secret = encodeBase64Url32(
            Uint8List.fromList(List<int>.filled(32, 5)),
          );
          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          final payload = MobilePairPayload(
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            hostKey: server.hostKeyPair.publicKeyBase64Url,
            hostName: 'Test MacBook Pro',
            secret: secret,
            expiresAt: DateTime.now().millisecondsSinceEpoch + 60000,
          );

          await expectLater(
            link.pairMobile(
              payload: payload,
              deviceName: 'iPhone',
              platform: DevicePlatform.ios,
            ),
            throwsA(
              isA<SecureLinkException>().having(
                (e) => e.code,
                'code',
                SecureLinkErrorCode.rejected,
              ),
            ),
          );
          expect(link.state.status, equals(SecureLinkStatus.disconnected));
        },
      );

      test(
        'paired reconnect: fast LAN wins within 220ms head-start without touching Relay',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
            lanHeadStart: const Duration(milliseconds: 220),
            lanAttemptTimeout: const Duration(milliseconds: 500),
          );
          addTearDown(link.close);

          final welcome = await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );

          expect(welcome.hostId, equals(server.hostId));
          expect(link.state.status, equals(SecureLinkStatus.ready));
          expect(link.activeChannel, equals(TransportChannel.lan));
          expect(server.lanConnections, equals(1));
          expect(server.relayPeerConnections, equals(0));
        },
      );

      test(
        'paired reconnect: slow LAN exceeding 500ms timeout falls back to Relay after 220ms head-start',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);
          server.lanAcceptDelay = const Duration(milliseconds: 700);

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
            lanHeadStart: const Duration(milliseconds: 220),
            lanAttemptTimeout: const Duration(milliseconds: 500),
          );
          addTearDown(link.close);

          final sw = Stopwatch()..start();
          final welcome = await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );
          sw.stop();

          expect(welcome.hostId, equals(server.hostId));
          expect(link.activeChannel, equals(TransportChannel.relay));
          expect(sw.elapsedMilliseconds, greaterThanOrEqualTo(200));
          expect(sw.elapsedMilliseconds, lessThan(650));
          expect(server.relayPeerConnections, equals(1));
        },
      );

      test(
        'paired reconnect: immediate LAN failure skips 220ms wait and falls back to Relay immediately',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          // Bind and immediately close a local socket to obtain a guaranteed refused port.
          final deadSocket = await ServerSocket.bind(
            InternetAddress.loopbackIPv4,
            0,
          );
          final deadPort = deadSocket.port;
          await deadSocket.close();

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
            lanHeadStart: const Duration(milliseconds: 220),
            lanAttemptTimeout: const Duration(milliseconds: 500),
          );
          addTearDown(link.close);

          final sw = Stopwatch()..start();
          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>['ws://127.0.0.1:$deadPort/ws'],
          );
          sw.stop();

          expect(link.activeChannel, equals(TransportChannel.relay));
          expect(sw.elapsedMilliseconds, lessThan(200));
        },
      );

      test(
        'paired reconnect race hot-switch & runtime hot-switch keep PigcodeRpcClient uninterrupted',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);
          // Relay finishes at ~230ms; LAN finishes at ~340ms (< 500ms timeout) -> triggers automatic race hot-switch!
          server
            ..lanAcceptDelay = const Duration(milliseconds: 340)
            ..welcomeLanAddresses = <String>[server.lanWsUrl];

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
            lanHeadStart: const Duration(milliseconds: 220),
            lanAttemptTimeout: const Duration(milliseconds: 500),
          );
          addTearDown(link.close);

          final upgradedToLan = Completer<void>();
          final statuses = <SecureLinkStatus>[];
          final sub = link.states.listen((state) {
            statuses.add(state.status);
            if (state.status == SecureLinkStatus.ready &&
                state.activeChannel == TransportChannel.lan &&
                !upgradedToLan.isCompleted) {
              upgradedToLan.complete();
            }
          });
          addTearDown(sub.cancel);

          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );
          expect(link.activeChannel, equals(TransportChannel.relay));

          final rpc = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc.close(closeTransport: false));

          // RPC works over Relay immediately.
          final onRelay = await rpc.hostStatus();
          expect(onRelay.runtime, equals('relay'));

          // Wait for race hot-switch to LAN.
          await upgradedToLan.future.timeout(const Duration(seconds: 2));
          expect(link.activeChannel, equals(TransportChannel.lan));

          // Same PigcodeRpcClient instance now rides over LAN seamlessly!
          final onLan = await rpc.hostStatus();
          expect(onLan.runtime, equals('lan'));

          // Runtime explicit hot switch back to Relay and back to LAN.
          server.lanAcceptDelay = Duration.zero;
          await link.hotSwitchToRelay();
          expect(link.activeChannel, equals(TransportChannel.relay));
          expect((await rpc.hostStatus()).runtime, equals('relay'));

          final switched = await link.tryHotSwitchToLan();
          expect(switched, isTrue);
          expect(link.activeChannel, equals(TransportChannel.lan));
          expect((await rpc.hostStatus()).runtime, equals('lan'));

          // No spurious disconnected state was ever emitted across all hot switches.
          expect(statuses, isNot(contains(SecureLinkStatus.disconnected)));
          expect(rpc.isClosed, isFalse);
        },
      );

      test(
        'revoked device receives device.revoked in Noise msg 1 and enters revoked state',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);
          server.revokeDevices = true;

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          await expectLater(
            link.connect(
              hostPublicKey: server.hostKeyPair.publicKey,
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
              lanAddresses: <String>[server.lanWsUrl],
            ),
            throwsA(
              isA<SecureLinkException>().having(
                (e) => e.code,
                'code',
                SecureLinkErrorCode.revoked,
              ),
            ),
          );
          expect(link.state.status, equals(SecureLinkStatus.revoked));
        },
      );

      test(
        'session.incompatible transitions SecureLink to incompatible with host version bounds',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);
          server.incompatibleVersion = true;

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          await expectLater(
            link.connect(
              hostPublicKey: server.hostKeyPair.publicKey,
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
            ),
            throwsA(
              isA<SecureLinkException>()
                  .having(
                    (e) => e.code,
                    'code',
                    SecureLinkErrorCode.incompatible,
                  )
                  .having((e) => e.minVersion, 'minVersion', 2)
                  .having((e) => e.maxVersion, 'maxVersion', 3),
            ),
          );
          expect(link.state.status, equals(SecureLinkStatus.incompatible));
          expect(link.state.incompatibleMinVersion, equals(2));
          expect(link.state.incompatibleMaxVersion, equals(3));
        },
      );

      test(
        'tool/loopback_initiator.dart completes Noise IK + single & >65519 B 9B fragmented echo',
        () async {
          final hostKeys = await NoiseStaticKeyPair.generate();
          final httpServer = await HttpServer.bind(
            InternetAddress.loopbackIPv4,
            0,
          );
          addTearDown(() => httpServer.close(force: true));

          final responderMeta = Completer<(String code, String hash)>();
          unawaited(() async {
            await for (final req in httpServer) {
              if (req.uri.path != '/ws') {
                req.response.statusCode = HttpStatus.notFound;
                await req.response.close();
                continue;
              }
              final ws = await WebSocketTransformer.upgrade(req);
              final channel = _ServerBinaryChannel(ws, TransportChannel.lan);
              final (session, _) = await NoiseFramedSession.handshakeResponder(
                channel: channel,
                localKeyPair: hostKeys,
                role: DeviceRole.mobile,
              );
              if (!responderMeta.isCompleted) {
                responderMeta.complete((
                  session.verificationCode,
                  bytesToHex(session.handshakeHash),
                ));
              }
              // Echo back 2 messages (single frame + >65519 B fragmented message).
              for (var i = 0; i < 2; i++) {
                final msg = await session.nextMessage(
                  timeout: const Duration(seconds: 5),
                );
                await session.sendBytes(msg);
              }
              await Future<void>.delayed(const Duration(milliseconds: 50));
              await session.close();
            }
          }());

          final result =
              await Process.run(Platform.resolvedExecutable, <String>[
                'run',
                'tool/loopback_initiator.dart',
                '--url',
                'ws://127.0.0.1:${httpServer.port}/ws',
                '--remote-public-key',
                hostKeys.publicKeyBase64Url,
                '--payload-bytes',
                '70000',
              ]);

          expect(
            result.exitCode,
            equals(0),
            reason: 'stderr: ${result.stderr}\nstdout: ${result.stdout}',
          );
          final output =
              jsonDecode((result.stdout as String).trim())
                  as Map<String, Object?>;
          final (expectedCode, expectedHash) = await responderMeta.future
              .timeout(const Duration(seconds: 5));

          expect(output['ok'], isTrue);
          expect(output['confirmationCode'], equals(expectedCode));
          expect(output['verificationCode'], equals(expectedCode));
          expect(output['handshakeHash'], equals(expectedHash));
          expect(output['fragmentedPayloadBytes'], equals(70000));
          expect(output['fragmentCount'], equals(2));
          expect(output['singleEchoVerified'], isTrue);
          expect(output['fragmentedEchoVerified'], isTrue);
          expect(output['echoVerified'], isTrue);
        },
      );

      test(
        'concurrent multi-LAN race succeeds via healthy address when first LAN address fails, and tryHotSwitchToLan preserves Relay on failure',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final deadSocket = await ServerSocket.bind(
            InternetAddress.loopbackIPv4,
            0,
          );
          final deadPort = deadSocket.port;
          await deadSocket.close();

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
            lanHeadStart: const Duration(milliseconds: 220),
            lanAttemptTimeout: const Duration(milliseconds: 500),
          );
          addTearDown(link.close);

          // Address #1 fails immediately, address #2 succeeds -> LAN wins without touching Relay.
          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[
              'ws://127.0.0.1:$deadPort/ws',
              server.lanWsUrl,
            ],
          );
          expect(link.activeChannel, equals(TransportChannel.lan));
          expect(server.relayPeerConnections, equals(0));

          // Switch to Relay, then attempt tryHotSwitchToLan against a dead LAN address:
          // must return false AND keep the Relay RPC session completely alive.
          await link.hotSwitchToRelay();
          expect(link.activeChannel, equals(TransportChannel.relay));
          final rpc = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc.close(closeTransport: false));

          final switched = await link.tryHotSwitchToLan(
            lanAddresses: <String>['ws://127.0.0.1:$deadPort/ws'],
          );
          expect(switched, isFalse);
          expect(link.activeChannel, equals(TransportChannel.relay));
          expect((await rpc.hostStatus()).runtime, equals('relay'));
        },
      );

      test(
        'rejects self-connection and surfaces Relay hostOffline clearly',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          // Self-connection must be rejected before dialing.
          final selfLink = SecureLink(
            localKeyPair: server.hostKeyPair,
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(selfLink.close);

          await expectLater(
            selfLink.connect(
              hostPublicKey: server.hostKeyPair.publicKey,
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
            ),
            throwsA(
              isA<SecureLinkException>().having(
                (e) => e.code,
                'code',
                SecureLinkErrorCode.selfConnectionForbidden,
              ),
            ),
          );

          // Offline host on Relay surfaces RelayErrorCode.hostOffline.
          server.hostOnlineOnRelay = false;
          final relayClient = RelayClient(allowInsecureLoopback: true);
          await expectLater(
            relayClient.connectPeer(
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
              hostId: server.hostId,
            ),
            throwsA(
              isA<RelayException>().having(
                (e) => e.code,
                'code',
                RelayErrorCode.hostOffline,
              ),
            ),
          );
        },
      );

      test(
        'reconnecting the same SecureLink after remote disconnect recreates incomingMessages and completes new RPCs',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );

          final rpc1 = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc1.close(closeTransport: false));
          expect((await rpc1.hostStatus()).runtime, equals('lan'));

          // Host forcibly drops the active session remotely.
          final disconnected = Completer<void>();
          final stateSub = link.states.listen((state) {
            if (state.status == SecureLinkStatus.disconnected &&
                !disconnected.isCompleted) {
              disconnected.complete();
            }
          });
          addTearDown(stateSub.cancel);

          await server.disconnectActiveHostSessions();
          await disconnected.future.timeout(const Duration(seconds: 3));
          await rpc1.done.timeout(const Duration(seconds: 3));
          expect(rpc1.isClosed, isTrue);
          expect(link.isClosed, isFalse);

          // Reconnect on the exact same SecureLink instance and verify new RPCs succeed.
          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );
          expect(link.isReady, isTrue);

          final rpc2 = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc2.close(closeTransport: false));
          expect((await rpc2.hostStatus()).runtime, equals('lan'));

          final bigBlob = 'R' * 75000;
          final echo = await rpc2.call(
            'test.reconnectEcho',
            params: <String, Object?>{'blob': bigBlob},
          );
          expect(
            (echo! as Map<String, Object?>)['params'],
            equals(<String, Object?>{'blob': bigBlob}),
          );
        },
      );

      test(
        'near-simultaneous Relay win and LAN arrival reliably upgrades to LAN without microtask race loss',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          // Repeat several times with tight LAN delay right after Relay so any
          // winner.complete -> activateSession microtask race would fail reliably.
          for (var attempt = 0; attempt < 5; attempt++) {
            server
              ..lanAcceptDelay = const Duration(milliseconds: 12)
              ..relayAcceptDelay = Duration.zero;

            final link = SecureLink(
              localKeyPair: await NoiseStaticKeyPair.generate(),
              relayClient: RelayClient(allowInsecureLoopback: true),
              lanHeadStart: Duration.zero,
              lanAttemptTimeout: const Duration(milliseconds: 500),
            );
            addTearDown(link.close);

            final lanReady = Completer<void>();
            final sub = link.states.listen((state) {
              if (state.status == SecureLinkStatus.ready &&
                  state.activeChannel == TransportChannel.lan &&
                  !lanReady.isCompleted) {
                lanReady.complete();
              }
            });
            addTearDown(sub.cancel);

            await link.connect(
              hostPublicKey: server.hostKeyPair.publicKey,
              relayUrl: server.relayWsUrl,
              relayToken: server.relayToken,
              lanAddresses: <String>[server.lanWsUrl],
            );

            if (link.activeChannel != TransportChannel.lan) {
              await lanReady.future.timeout(const Duration(seconds: 2));
            }
            expect(link.activeChannel, equals(TransportChannel.lan));

            final rpc = PigcodeRpcClient(transport: link);
            expect((await rpc.hostStatus()).runtime, equals('lan'));
            await rpc.close();
          }
        },
      );

      test(
        'live device.revoked control frame on ready session transitions SecureLink to revoked immediately',
        () async {
          final server = await _MockHostAndRelayServer.start();
          addTearDown(server.close);

          final link = SecureLink(
            localKeyPair: await NoiseStaticKeyPair.generate(),
            relayClient: RelayClient(allowInsecureLoopback: true),
          );
          addTearDown(link.close);

          await link.connect(
            hostPublicKey: server.hostKeyPair.publicKey,
            relayUrl: server.relayWsUrl,
            relayToken: server.relayToken,
            lanAddresses: <String>[server.lanWsUrl],
          );

          final rpc = PigcodeRpcClient(transport: link);
          addTearDown(() => rpc.close(closeTransport: false));
          final protocolErrors = <Object>[];
          final errSub = rpc.protocolErrors.listen(protocolErrors.add);
          addTearDown(errSub.cancel);

          expect((await rpc.hostStatus()).runtime, equals('lan'));

          final revoked = Completer<SecureLinkState>();
          final stateSub = link.states.listen((state) {
            if (state.status == SecureLinkStatus.revoked &&
                !revoked.isCompleted) {
              revoked.complete(state);
            }
          });
          addTearDown(stateSub.cancel);

          await server.revokeActiveHostSessions();
          final revokedState = await revoked.future.timeout(
            const Duration(seconds: 3),
          );
          expect(revokedState.status, equals(SecureLinkStatus.revoked));
          expect(
            revokedState.error,
            isA<SecureLinkException>().having(
              (e) => e.code,
              'code',
              SecureLinkErrorCode.revoked,
            ),
          );
          await rpc.done.timeout(const Duration(seconds: 3));
          expect(protocolErrors, isEmpty);
        },
      );
    },
  );
}
