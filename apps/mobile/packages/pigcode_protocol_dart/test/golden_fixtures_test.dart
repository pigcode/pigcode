import 'dart:convert';
import 'dart:io';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';
import 'package:test/test.dart';

File _resolveFixture(String fileName) {
  final candidates = <String>[
    '../../../../crates/pigcode-protocol/fixtures/$fileName',
    '../../crates/pigcode-protocol/fixtures/$fileName',
    'crates/pigcode-protocol/fixtures/$fileName',
  ];
  for (final candidate in candidates) {
    final file = File(candidate);
    if (file.existsSync()) {
      return file;
    }
  }
  throw StateError(
    'Unable to locate fixture "$fileName" from cwd "${Directory.current.path}".',
  );
}

Map<String, Object?> _loadJsonFixture(String fileName) {
  final raw = _resolveFixture(fileName).readAsStringSync();
  final decoded = jsonDecode(raw);
  if (decoded is! Map<String, Object?>) {
    throw StateError('Fixture "$fileName" root must be a JSON object.');
  }
  return decoded;
}

Map<String, Object?> _asMap(Object? value) {
  if (value is Map<String, Object?>) {
    return value;
  }
  throw StateError('Expected JSON object, got $value');
}

List<Object?> _asList(Object? value) {
  if (value is List<Object?>) {
    return value;
  }
  throw StateError('Expected JSON list, got $value');
}

void _expectRoundtrip<T>({
  required String name,
  required Map<String, Object?> expected,
  required T Function(Map<String, Object?> json) fromJson,
  required Map<String, Object?> Function(T value) toJson,
}) {
  final parsed = fromJson(expected);
  final reencoded = toJson(parsed);
  expect(
    reencoded,
    equals(expected),
    reason: 'JSON roundtrip mismatch for $name',
  );
  final reparsed = fromJson(reencoded);
  expect(reparsed, equals(parsed), reason: 'Value equality mismatch for $name');
  expect(
    reparsed.hashCode,
    equals(parsed.hashCode),
    reason: 'hashCode mismatch for $name',
  );
}

void main() {
  group('protocol-v1-golden.json cross-language contract', () {
    late Map<String, Object?> fixture;

    setUpAll(() {
      fixture = _loadJsonFixture('protocol-v1-golden.json');
    });

    test('protocol constants, error codes, and method catalogs match Rust', () {
      expect(fixture['version'], equals(ProtocolConstants.protocolVersion));

      final constants = _asMap(fixture['constants']);
      expect(
        constants['protocolVersion'],
        equals(ProtocolConstants.protocolVersion),
      );
      expect(
        constants['minProtocolVersion'],
        equals(ProtocolConstants.minProtocolVersion),
      );
      expect(
        constants['maxProtocolVersion'],
        equals(ProtocolConstants.maxProtocolVersion),
      );
      expect(
        constants['jsonrpcVersion'],
        equals(ProtocolConstants.jsonRpcVersion),
      );
      expect(
        constants['maxNoiseCiphertextBytes'],
        equals(ProtocolConstants.maxNoiseCiphertextBytes),
      );
      expect(
        constants['noiseAeadTagBytes'],
        equals(ProtocolConstants.noiseAeadTagBytes),
      );
      expect(
        constants['maxNoisePlaintextBytes'],
        equals(ProtocolConstants.maxNoisePlaintextBytes),
      );
      expect(
        constants['fragmentHeaderBytes'],
        equals(ProtocolConstants.fragmentHeaderBytes),
      );
      expect(
        constants['maxFragmentChunkBytes'],
        equals(ProtocolConstants.maxFragmentChunkBytes),
      );
      expect(
        constants['mobileMaxMessageBytes'],
        equals(ProtocolConstants.mobileMaxMessageBytes),
      );
      expect(
        constants['desktopMaxMessageBytes'],
        equals(ProtocolConstants.desktopMaxMessageBytes),
      );
      expect(
        constants['noiseProtocolName'],
        equals(ProtocolConstants.noiseProtocolName),
      );
      expect(
        constants['noiseDefaultPrologue'],
        equals(ProtocolConstants.noiseDefaultPrologue),
      );
      expect(
        constants['pairingCheckDomain'],
        equals(ProtocolConstants.pairingCheckDomain),
      );

      final errorCodes = _asList(fixture['errorCodes']).cast<String>();
      expect(errorCodes, hasLength(14));
      for (final wire in errorCodes) {
        final parsed = ErrorCode.fromJson(wire);
        expect(
          parsed,
          isNot(ErrorCode.unknown),
          reason: 'ErrorCode "$wire" must be known',
        );
        expect(parsed.toJson(), equals(wire));
      }
      expect(ErrorCodes.forbidden, equals('FORBIDDEN'));
      expect(ErrorCode.internalError.defaultRetryable, isTrue);
      expect(ErrorCode.threadBusy.defaultRetryable, isTrue);
      expect(ErrorCode.runQueueFull.defaultRetryable, isTrue);
      expect(ErrorCode.agentUnavailable.defaultRetryable, isTrue);
      expect(ErrorCode.forbidden.defaultRetryable, isFalse);

      final adminErrorCodes = _asList(
        fixture['adminErrorCodes'],
      ).cast<String>();
      expect(adminErrorCodes, hasLength(6));
      for (final wire in adminErrorCodes) {
        final parsed = AdminErrorCode.fromJson(wire);
        expect(parsed, isNot(AdminErrorCode.unknown));
        expect(parsed.toJson(), equals(wire));
      }
      expect(AdminErrorCodes.requestTooLarge, equals('REQUEST_TOO_LARGE'));

      final methods = _asMap(fixture['methods']);
      expect(_asList(methods['shared']), equals(RpcMethods.mobileAllowed));
      expect(
        _asList(methods['notifications']),
        equals(<String>[
          RpcNotifications.projectChanged,
          RpcNotifications.threadChanged,
          RpcNotifications.threadEvent,
          RpcNotifications.threadDelta,
          RpcNotifications.threadContextUsage,
          RpcNotifications.threadRewound,
          RpcNotifications.requestPending,
          RpcNotifications.requestResolved,
          RpcNotifications.capabilitiesChanged,
          RpcNotifications.terminalOutput,
          RpcNotifications.terminalExit,
          RpcNotifications.botChanged,
          RpcNotifications.botTaskChanged,
          RpcNotifications.botItemChanged,
          RpcNotifications.botRoutineRunChanged,
          RpcNotifications.botEstopChanged,
          RpcNotifications.botLearningChanged,
          RpcNotifications.botConnectorChanged,
          RpcNotifications.botConnectorPairingChanged,
          RpcNotifications.botChannelChanged,
          RpcNotifications.botChannelMessageAppended,
          RpcNotifications.botChannelDispatchChanged,
          RpcNotifications.kbChanged,
          RpcNotifications.kbNoteChanged,
          RpcNotifications.kbSchemaChanged,
        ]),
      );
      expect(
        _asList(methods['desktopOnly']),
        equals(DesktopOnlyRpcMethods.all),
      );
      expect(_asList(methods['admin']), equals(AdminMethods.all));
      expect(
        _asList(methods['reservedExtensionNamespaces']),
        equals(RpcMethods.reservedExtensionNamespaces),
      );
    });

    test(
      'all JSON-RPC 2.0 envelopes roundtrip cleanly via RpcMessage sealed hierarchy',
      () {
        for (final entry in _asList(fixture['rpcMessages'])) {
          final map = _asMap(entry);
          final name = map['name'] as String;
          final value = _asMap(map['value']);
          _expectRoundtrip<RpcMessage>(
            name: name,
            expected: value,
            fromJson: RpcMessage.fromJson,
            toJson: (m) => m.toJson(),
          );
        }

        final successNull = RpcMessage.fromJson(
          _asMap(_asMap(_asList(fixture['rpcMessages'])[3])['value']),
        );
        expect(successNull, isA<RpcSuccess>());
        expect((successNull as RpcSuccess).result, isNull);
      },
    );

    test(
      'all domain entities, all 19 ThreadEventPayloads, and all 11 HostEvents roundtrip',
      () {
        final domain = _asMap(fixture['domain']);

        for (final entry in _asList(domain['projects'])) {
          final map = _asMap(entry);
          final name = map['name'] as String;
          final value = _asMap(map['value']);
          _expectRoundtrip<ProjectSummary>(
            name: name,
            expected: value,
            fromJson: ProjectSummary.fromJson,
            toJson: (v) => v.toJson(),
          );
          if (name == 'mobile-redacted-project') {
            final parsed = ProjectSummary.fromJson(value);
            expect(parsed.rootPath, isNull);
            expect(parsed.toJson().containsKey('rootPath'), isFalse);
          }
        }

        for (final entry in _asList(domain['threads'])) {
          final map = _asMap(entry);
          _expectRoundtrip<ThreadSummary>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: ThreadSummary.fromJson,
            toJson: (v) => v.toJson(),
          );
        }

        for (final entry in _asList(domain['runs'])) {
          final map = _asMap(entry);
          _expectRoundtrip<RunSummary>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: RunSummary.fromJson,
            toJson: (v) => v.toJson(),
          );
        }

        final threadEvents = _asList(domain['threadEvents']);
        expect(threadEvents, hasLength(19));
        for (final entry in threadEvents) {
          final map = _asMap(entry);
          final name = map['name'] as String;
          final value = _asMap(map['value']);
          _expectRoundtrip<ThreadEvent>(
            name: name,
            expected: value,
            fromJson: ThreadEvent.fromJson,
            toJson: (v) => v.toJson(),
          );
          final parsed = ThreadEvent.fromJson(value);
          expect(
            parsed.payload,
            isNot(isA<ThreadEventPayloadUnknown>()),
            reason: name,
          );
        }

        for (final entry in _asList(domain['pendingRequests'])) {
          final map = _asMap(entry);
          _expectRoundtrip<PendingRequestView>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: PendingRequestView.fromJson,
            toJson: (v) => v.toJson(),
          );
        }

        final hostEvents = _asList(domain['hostEvents']);
        expect(hostEvents, hasLength(11));
        for (final entry in hostEvents) {
          final map = _asMap(entry);
          final name = map['name'] as String;
          final value = _asMap(map['value']);
          _expectRoundtrip<HostEvent>(
            name: name,
            expected: value,
            fromJson: HostEvent.fromJson,
            toJson: (v) => v.toJson(),
          );
          expect(
            HostEvent.fromJson(value),
            isNot(isA<HostEventUnknown>()),
            reason: name,
          );
        }

        _expectRoundtrip<DeviceSummary>(
          name: 'deviceSummary',
          expected: _asMap(domain['deviceSummary']),
          fromJson: DeviceSummary.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<HostSummary>(
          name: 'hostSummary',
          expected: _asMap(domain['hostSummary']),
          fromJson: HostSummary.fromJson,
          toJson: (v) => v.toJson(),
        );
        // Older hosts omitted the enabled flag for active instances.
        final fromOldHost = Map<String, Object?>.of(
          _asMap(domain['agentInstanceOption']),
        )..remove('enabled');
        expect(AgentInstanceOption.fromJson(fromOldHost).enabled, isTrue);
        expect(
          AgentInstanceOption.fromJson({
            ...fromOldHost,
            'enabled': false,
          }).enabled,
          isFalse,
        );
        expect(
          AgentInstanceOption.fromJson(fromOldHost).toJson()['enabled'],
          isTrue,
        );
        _expectRoundtrip<AgentInstanceOption>(
          name: 'agentInstanceOption',
          expected: _asMap(domain['agentInstanceOption']),
          fromJson: AgentInstanceOption.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<WorktreeSummary>(
          name: 'worktreeSummary',
          expected: _asMap(domain['worktreeSummary']),
          fromJson: WorktreeSummary.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<CheckpointSummary>(
          name: 'checkpointSummary',
          expected: _asMap(domain['checkpointSummary']),
          fromJson: CheckpointSummary.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<CommandReceipt>(
          name: 'commandReceipt',
          expected: _asMap(domain['commandReceipt']),
          fromJson: CommandReceipt.fromJson,
          toJson: (v) => v.toJson(),
        );
      },
    );

    test('all RPC method payload fixtures roundtrip cleanly', () {
      for (final entry in _asList(fixture['methodPayloads'])) {
        final map = _asMap(entry);
        final type = map['type'] as String;
        final value = _asMap(map['value']);

        switch (type) {
          case 'HostStatusResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: HostStatusResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RelayAcknowledgeParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RelayAcknowledgeParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RelayAcknowledgeResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RelayAcknowledgeResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ProjectListParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ProjectListParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ProjectListResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ProjectListResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadListParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadListParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadDraftOptionsResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadDraftOptionsResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadCreateParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadCreateParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadUpdateParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadUpdateParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadSubscribeParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadSubscribeParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadSubscribeResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadSubscribeResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadEventsParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadEventsParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunStartParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunStartParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunStartResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunStartResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunInterruptParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunInterruptParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunInterruptResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunInterruptResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunRespondApprovalParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunRespondApprovalParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunRespondApprovalResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunRespondApprovalResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunAnswerQuestionParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunAnswerQuestionParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunAnswerQuestionResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunAnswerQuestionResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadDeltaParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadDeltaParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RequestResolvedParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RequestResolvedParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'CheckpointDiffParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: CheckpointDiffParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'CheckpointDiffResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: CheckpointDiffResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PairingStartParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PairingStartParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PairingViewResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PairingViewResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'AgentConfigureParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: AgentConfigureParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'SkillListResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: SkillListResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'AgentProbeResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: AgentProbeResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'AcpRegistryListResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: AcpRegistryListResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'AgentUsageCheckParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: AgentUsageCheckParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'AgentUsageCheckResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: AgentUsageCheckResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PushRegisterParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PushRegisterParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PushRegisterResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PushRegisterResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PushUnregisterParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PushUnregisterParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'PushUnregisterResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: PushUnregisterResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'TerminalOpenParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: TerminalOpenParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'TerminalOpenResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: TerminalOpenResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'TerminalOutputNotification':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: TerminalOutputNotification.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'TerminalExitNotification':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: TerminalExitNotification.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunSteerParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunSteerParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'RunSteerResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: RunSteerResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadRewindParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadRewindParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadRewindResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadRewindResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadForkParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadForkParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadForkResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadForkResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadCompactParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadCompactParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadCompactResult':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadCompactResult.fromJson,
              toJson: (v) => v.toJson(),
            );
          case 'ThreadRewoundParams':
            _expectRoundtrip(
              name: type,
              expected: value,
              fromJson: ThreadRewoundParams.fromJson,
              toJson: (v) => v.toJson(),
            );
          default:
            fail('Unhandled methodPayload type "$type"');
        }
      }
    });

    test(
      'pairing payloads, Noise msg0/msg1, handshake frames, and admin contracts roundtrip',
      () {
        final pairing = _asMap(fixture['pairing']);
        _expectRoundtrip<MobilePairPayload>(
          name: 'mobilePairPayload',
          expected: _asMap(pairing['mobilePairPayload']),
          fromJson: MobilePairPayload.fromJson,
          toJson: (v) => v.toJson(),
        );
        for (final entry in _asList(pairing['desktopPairPayloads'])) {
          final map = _asMap(entry);
          _expectRoundtrip<DesktopPairPayload>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: DesktopPairPayload.fromJson,
            toJson: (v) => v.toJson(),
          );
        }
        for (final entry in _asList(pairing['noiseMsg0Payloads'])) {
          final map = _asMap(entry);
          _expectRoundtrip<NoiseMsg0Payload>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: NoiseMsg0Payload.fromJson,
            toJson: (v) => v.toJson(),
          );
        }
        for (final entry in _asList(pairing['noiseMsg1Payloads'])) {
          final map = _asMap(entry);
          _expectRoundtrip<NoiseMsg1Payload>(
            name: map['name'] as String,
            expected: _asMap(map['value']),
            fromJson: NoiseMsg1Payload.fromJson,
            toJson: (v) => v.toJson(),
          );
        }
        final handshakeFrames = _asList(pairing['handshakeControlFrames']);
        expect(handshakeFrames, hasLength(8));
        for (final entry in handshakeFrames) {
          final map = _asMap(entry);
          final name = map['name'] as String;
          final value = _asMap(map['value']);
          _expectRoundtrip<HandshakeControlFrame>(
            name: name,
            expected: value,
            fromJson: HandshakeControlFrame.fromJson,
            toJson: (v) => v.toJson(),
          );
          expect(
            HandshakeControlFrame.fromJson(value),
            isNot(isA<HandshakeControlFrameUnknown>()),
            reason: name,
          );
        }

        final admin = _asMap(fixture['admin']);
        _expectRoundtrip<HostLockRecord>(
          name: 'hostLockRecord',
          expected: _asMap(admin['hostLockRecord']),
          fromJson: HostLockRecord.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<AdminRequest>(
          name: 'adminRequest',
          expected: _asMap(admin['adminRequest']),
          fromJson: AdminRequest.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<AdminResponse>(
          name: 'adminResponseOk',
          expected: _asMap(admin['adminResponseOk']),
          fromJson: AdminResponse.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<AdminResponse>(
          name: 'adminResponseErr',
          expected: _asMap(admin['adminResponseErr']),
          fromJson: AdminResponse.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<HostStopParams>(
          name: 'hostStopParams',
          expected: _asMap(admin['hostStopParams']),
          fromJson: HostStopParams.fromJson,
          toJson: (v) => v.toJson(),
        );
        _expectRoundtrip<HostStopResult>(
          name: 'hostStopResult',
          expected: _asMap(admin['hostStopResult']),
          fromJson: HostStopResult.fromJson,
          toJson: (v) => v.toJson(),
        );
      },
    );

    test(
      'forward-compatible parsing ignores unknown fields and degrades unknown codes/variants',
      () {
        for (final entry in _asList(fixture['forwardCompatibleCases'])) {
          final map = _asMap(entry);
          final type = map['type'] as String;
          final raw = _asMap(map['raw']);

          switch (type) {
            case 'RpcMessage':
              final parsed = RpcMessage.fromJson(raw);
              expect(parsed, isA<RpcRequest>());
              expect((parsed as RpcRequest).id, equals('req-future-1'));
            case 'RpcFailure':
              final parsed = RpcFailure.fromJson(raw);
              expect(parsed.error.code, equals(ErrorCode.unknown));
              expect(parsed.error.retryable, isTrue);
            case 'ProjectSummary':
              final parsed = ProjectSummary.fromJson(raw);
              expect(parsed.name, equals('future-repo'));
            case 'ThreadSummary':
              final parsed = ThreadSummary.fromJson(raw);
              expect(parsed.title, equals('Forward compat thread'));
            case 'ThreadEvent':
              final parsed = ThreadEvent.fromJson(raw);
              expect(parsed.payload, isA<ThreadEventPayloadUnknown>());
              final unknown = parsed.payload as ThreadEventPayloadUnknown;
              expect(unknown.rawKind, equals('future-telemetry-sample'));
              expect(unknown.rawJson['tokensUsed'], equals(1234));
              expect(
                unknown.toJson()['kind'],
                equals('future-telemetry-sample'),
              );
            case 'HandshakeControlFrame':
              final parsed = HandshakeControlFrame.fromJson(raw);
              expect(parsed, isA<HandshakeControlFrameSessionWelcome>());
              final welcome = parsed as HandshakeControlFrameSessionWelcome;
              expect(welcome.capabilities, isEmpty);
              expect(welcome.lanAddresses, isEmpty);
              expect(welcome.extensions, equals(<String, Object?>{}));
            default:
              fail('Unhandled forwardCompatibleCases type "$type"');
          }
        }
      },
    );

    test(
      'every Dart enum and sealed union degrades unknown wire values gracefully',
      () {
        final dartCases = _asMap(fixture['dartUnknownEnumAndUnionCases']);
        final unknownEnums = _asMap(dartCases['unknownEnumStrings']);

        expect(
          ErrorCode.fromJson(unknownEnums['ErrorCode']),
          equals(ErrorCode.unknown),
        );
        expect(
          AdminErrorCode.fromJson(unknownEnums['AdminErrorCode']),
          equals(AdminErrorCode.unknown),
        );
        expect(
          DeviceRole.fromJson(unknownEnums['DeviceRole']),
          equals(DeviceRole.unknown),
        );
        expect(
          DevicePlatform.fromJson(unknownEnums['DevicePlatform']),
          equals(DevicePlatform.unknown),
        );
        expect(
          ThreadStatus.fromJson(unknownEnums['ThreadStatus']),
          equals(ThreadStatus.unknown),
        );
        expect(
          RunStatus.fromJson(unknownEnums['RunStatus']),
          equals(RunStatus.unknown),
        );
        expect(
          PermissionMode.fromJson(unknownEnums['PermissionMode']),
          equals(PermissionMode.unknown),
        );
        expect(
          PendingRequestKind.fromJson(unknownEnums['PendingRequestKind']),
          equals(PendingRequestKind.unknown),
        );
        expect(
          ApprovalDecision.fromJson(unknownEnums['ApprovalDecision']),
          equals(ApprovalDecision.unknown),
        );
        expect(
          RequestActionState.fromJson(unknownEnums['RequestActionState']),
          equals(RequestActionState.unknown),
        );
        expect(
          CheckpointPhase.fromJson(unknownEnums['CheckpointPhase']),
          equals(CheckpointPhase.unknown),
        );
        expect(
          NoticeLevel.fromJson(unknownEnums['NoticeLevel']),
          equals(NoticeLevel.unknown),
        );
        expect(
          DeltaKind.fromJson(unknownEnums['DeltaKind']),
          equals(DeltaKind.unknown),
        );
        expect(
          PlanStepStatus.fromJson(unknownEnums['PlanStepStatus']),
          equals(PlanStepStatus.unknown),
        );
        expect(
          WorktreeStatus.fromJson(unknownEnums['WorktreeStatus']),
          equals(WorktreeStatus.unknown),
        );
        expect(
          HandshakeStage.fromJson(unknownEnums['HandshakeStage']),
          equals(HandshakeStage.unknown),
        );
        expect(
          TransportChannel.fromJson(unknownEnums['TransportChannel']),
          equals(TransportChannel.unknown),
        );
        expect(
          RelayProbeStatus.fromJson(unknownEnums['RelayProbeStatus']),
          equals(RelayProbeStatus.unknown),
        );
        expect(
          RelayResultStatus.fromJson(unknownEnums['RelayResultStatus']),
          equals(RelayResultStatus.unknown),
        );
        expect(
          RelayHostLifecycleState.fromJson(
            unknownEnums['RelayHostLifecycleState'],
          ),
          equals(RelayHostLifecycleState.unknown),
        );
        expect(
          RelayHostStatusState.fromJson(unknownEnums['RelayHostStatusState']),
          equals(RelayHostStatusState.unknown),
        );
        expect(
          RelayApnsEnvironment.fromJson(unknownEnums['RelayApnsEnvironment']),
          equals(RelayApnsEnvironment.unknown),
        );
        expect(
          RelayPushStatus.fromJson(unknownEnums['RelayPushStatus']),
          equals(RelayPushStatus.unknown),
        );
        expect(
          CapabilityChangeKind.fromJson(unknownEnums['CapabilityChangeKind']),
          equals(CapabilityChangeKind.unknown),
        );
        expect(
          AcpDistributionKind.fromJson(unknownEnums['AcpDistributionKind']),
          equals(AcpDistributionKind.unknown),
        );

        expect(
          KbAgentPolicy.fromJson(unknownEnums['KbAgentPolicy']),
          equals(KbAgentPolicy.unknown),
        );
        expect(
          KbNoteChangeKind.fromJson(unknownEnums['KbNoteChangeKind']),
          equals(KbNoteChangeKind.unknown),
        );
        expect(
          KbSchemaChangeKind.fromJson(unknownEnums['KbSchemaChangeKind']),
          equals(KbSchemaChangeKind.unknown),
        );
        expect(
          KbFieldKind.fromJson(unknownEnums['KbFieldKind']),
          equals(KbFieldKind.unknown),
        );
        expect(
          KbDiagnosticKind.fromJson(unknownEnums['KbDiagnosticKind']),
          equals(KbDiagnosticKind.unknown),
        );
        expect(
          KbViewLayout.fromJson(unknownEnums['KbViewLayout']),
          equals(KbViewLayout.unknown),
        );
        expect(
          KbFilterOp.fromJson(unknownEnums['KbFilterOp']),
          equals(KbFilterOp.unknown),
        );

        final unknownUnions = _asMap(dartCases['unknownTaggedUnions']);

        final unknownEvent = ThreadEventPayload.fromJson(
          _asMap(unknownUnions['ThreadEventPayload']),
        );
        expect(unknownEvent, isA<ThreadEventPayloadUnknown>());
        expect(unknownEvent.kind, equals('future-custom-event'));
        expect(
          unknownEvent.toJson(),
          equals(_asMap(unknownUnions['ThreadEventPayload'])),
        );

        final unknownHostEvent = HostEvent.fromJson(
          _asMap(unknownUnions['HostEvent']),
        );
        expect(unknownHostEvent, isA<HostEventUnknown>());
        expect(unknownHostEvent.type, equals('future-host-event'));
        expect(
          unknownHostEvent.toJson(),
          equals(_asMap(unknownUnions['HostEvent'])),
        );

        final unknownSkillScope = SkillScope.fromJson(
          _asMap(unknownUnions['SkillScope']),
        );
        expect(unknownSkillScope, isA<SkillScopeUnknown>());
        expect(unknownSkillScope.kind, equals('workspace-tier'));
        expect(
          unknownSkillScope.toJson(),
          equals(_asMap(unknownUnions['SkillScope'])),
        );

        final unknownSkillSource = SkillSource.fromJson(
          _asMap(unknownUnions['SkillSource']),
        );
        expect(unknownSkillSource, isA<SkillSourceUnknown>());
        expect(unknownSkillSource.kind, equals('remote-catalog'));
        expect(
          unknownSkillSource.toJson(),
          equals(_asMap(unknownUnions['SkillSource'])),
        );

        final unknownRelay = RelayControlFrame.fromJson(
          _asMap(unknownUnions['RelayControlFrame']),
        );
        expect(unknownRelay, isA<RelayControlFrameUnknown>());
        expect(unknownRelay.type, equals('relay.futureControl'));
        expect(
          unknownRelay.toJson(),
          equals(_asMap(unknownUnions['RelayControlFrame'])),
        );

        final unknownHandshake = HandshakeControlFrame.fromJson(
          _asMap(unknownUnions['HandshakeControlFrame']),
        );
        expect(unknownHandshake, isA<HandshakeControlFrameUnknown>());
        expect(unknownHandshake.type, equals('session.futureNotice'));
        expect(
          unknownHandshake.toJson(),
          equals(_asMap(unknownUnions['HandshakeControlFrame'])),
        );

        final unknownMsg0 = NoiseMsg0Payload.fromJson(
          _asMap(unknownUnions['NoiseMsg0Payload']),
        );
        expect(unknownMsg0, isA<NoiseMsg0PayloadUnknown>());
        expect(unknownMsg0.type, equals('device.futureAttach'));
        expect(
          unknownMsg0.toJson(),
          equals(_asMap(unknownUnions['NoiseMsg0Payload'])),
        );

        final unknownMsg1 = NoiseMsg1Payload.fromJson(
          _asMap(unknownUnions['NoiseMsg1Payload']),
        );
        expect(unknownMsg1, isA<NoiseMsg1PayloadUnknown>());
        expect(unknownMsg1.type, equals('device.futureWarning'));
        expect(
          unknownMsg1.toJson(),
          equals(_asMap(unknownUnions['NoiseMsg1Payload'])),
        );
        final unknownFilter = KbFilterExpr.fromJson(
          _asMap(unknownUnions['KbFilterExpr']),
        );
        expect(unknownFilter, isA<KbFilterExprUnknown>());
        expect(unknownFilter.kind, equals('fuzzy_match'));
        expect(
          unknownFilter.toJson(),
          equals(_asMap(unknownUnions['KbFilterExpr'])),
        );
      },
    );

    test(
      'malformed JSON payloads throw FormatException instead of TypeError',
      () {
        expect(
          () => RpcMessage.fromJson(<String, Object?>{'jsonrpc': '2.0'}),
          throwsFormatException,
        );
        expect(
          () => ProjectSummary.fromJson(<String, Object?>{'id': 42}),
          throwsFormatException,
        );
        expect(
          () => HostStopParams.fromJson(<String, Object?>{'reason': 123}),
          throwsFormatException,
        );
      },
    );

    test(
      'ModelEffortOption, AgentModelOption efforts, and effort RPC params roundtrip cleanly',
      () {
        _expectRoundtrip<ModelEffortOption>(
          name: 'ModelEffortOption',
          expected: const <String, Object?>{
            'value': 'xhigh',
            'label': 'Extra High',
          },
          fromJson: ModelEffortOption.fromJson,
          toJson: (v) => v.toJson(),
        );

        _expectRoundtrip<AgentModelOption>(
          name: 'AgentModelOption/withEfforts',
          expected: const <String, Object?>{
            'id': 'gemini-4-neon',
            'displayName': 'Gemini 4 Neon',
            'efforts': <Object?>[
              <String, Object?>{'value': 'low', 'label': 'Low'},
              <String, Object?>{'value': 'medium', 'label': 'Medium'},
              <String, Object?>{'value': 'high', 'label': 'High'},
              <String, Object?>{'value': 'xhigh', 'label': 'Extra High'},
            ],
            'defaultEffort': 'medium',
          },
          fromJson: AgentModelOption.fromJson,
          toJson: (v) => v.toJson(),
        );

        final bareModel = AgentModelOption.fromJson(const <String, Object?>{
          'id': 'gemini-pro-orchestrator',
          'displayName': 'Orchestrator (Carbon)',
        });
        expect(bareModel.efforts, isEmpty);
        expect(bareModel.defaultEffort, isNull);
        expect(bareModel.toJson().containsKey('efforts'), isFalse);
        expect(bareModel.toJson().containsKey('defaultEffort'), isFalse);

        _expectRoundtrip<ThreadCreateParams>(
          name: 'ThreadCreateParams/withEffort',
          expected: const <String, Object?>{
            'commandId': 'cmd-effort-1',
            'projectId': 'proj-1',
            'instanceId': 'antigravity-acp',
            'modelId': 'gemini-4-neon',
            'effort': 'xhigh',
            'permissionMode': 'full-access',
            'text': 'Run full diagnostics',
          },
          fromJson: ThreadCreateParams.fromJson,
          toJson: (v) => v.toJson(),
        );

        final createNoEffort =
            ThreadCreateParams.fromJson(const <String, Object?>{
              'commandId': 'cmd-effort-2',
              'projectId': 'proj-1',
              'instanceId': 'antigravity-acp',
              'permissionMode': 'full-access',
              'text': 'No effort specified',
            });
        expect(createNoEffort.effort, isNull);
        expect(createNoEffort.toJson().containsKey('effort'), isFalse);

        _expectRoundtrip<RunStartParams>(
          name: 'RunStartParams/withEffort',
          expected: const <String, Object?>{
            'commandId': 'cmd-run-effort-1',
            'threadId': 'th-1',
            'text': 'Continue analysis',
            'instanceId': 'claude-default',
            'modelId': 'claude-opus-5-5',
            'effort': 'high',
          },
          fromJson: RunStartParams.fromJson,
          toJson: (v) => v.toJson(),
        );

        final runNoEffort = RunStartParams.fromJson(const <String, Object?>{
          'commandId': 'cmd-run-effort-2',
          'threadId': 'th-1',
          'text': 'Continue default',
        });
        expect(runNoEffort.effort, isNull);
        expect(runNoEffort.toJson().containsKey('effort'), isFalse);
      },
    );

    test(
      'Knowledge Base DTOs, recursive FilterExpr, chunked assets, and constants roundtrip',
      () {
        expect(KbConstants.schemaVersion, equals(1));
        expect(KbConstants.assetMaxChunkBytes, equals(32 * 1024));
        expect(RpcMethods.kbList, equals('kb.list'));
        expect(RpcMethods.kbAssetUploadChunk, equals('kb.asset.uploadChunk'));
        expect(DesktopOnlyRpcMethods.kbCreate, equals('kb.create'));
        expect(
          DesktopOnlyRpcMethods.kbImportExternal,
          equals('kb.importExternal'),
        );
        expect(RpcNotifications.kbNoteChanged, equals('kb.noteChanged'));

        _expectRoundtrip<KbSummary>(
          name: 'KbSummary/mobileRedacted',
          expected: const <String, Object?>{
            'id': 'kb_01JXYZ9A8B7C6D5E4F3G2H1J0K',
            'hostId': 'local',
            'name': 'Engineering KB',
            'description': 'Specs and ADRs',
            'globalEnabled': true,
            'defaultAgentPolicy': 'approval_write',
            'trashRetentionDays': 30,
            'hasMetaLayer': true,
            'noteCount': 12,
            'createdAt': '2026-12-07T10:00:00Z',
            'updatedAt': '2026-12-07T12:00:00Z',
          },
          fromJson: KbSummary.fromJson,
          toJson: (v) => v.toJson(),
        );

        _expectRoundtrip<KbFilterExpr>(
          name: 'KbFilterExpr/recursive',
          expected: const <String, Object?>{
            'kind': 'and',
            'conditions': <Object?>[
              <String, Object?>{
                'kind': 'condition',
                'field': 'status',
                'cmp': 'neq',
                'value': 'deprecated',
              },
              <String, Object?>{
                'kind': 'not',
                'condition': <String, Object?>{
                  'kind': 'condition',
                  'field': r'$tags',
                  'cmp': 'is_empty',
                },
              },
            ],
          },
          fromJson: KbFilterExpr.fromJson,
          toJson: (v) => v.toJson(),
        );

        _expectRoundtrip<KbTreeNode>(
          name: 'KbTreeNode/recursive',
          expected: const <String, Object?>{
            'kind': 'folder',
            'name': 'adr',
            'relPath': 'adr',
            'children': <Object?>[
              <String, Object?>{
                'kind': 'note',
                'name': '0003.md',
                'relPath': 'adr/0003.md',
                'noteKey': 'nt_01JXYZ9A8B7C6D5E4F3G2H1J0K',
                'title': 'ADR 0003',
                'noteType': 'adr',
              },
            ],
          },
          fromJson: KbTreeNode.fromJson,
          toJson: (v) => v.toJson(),
        );

        _expectRoundtrip<KbAssetReadChunkResult>(
          name: 'KbAssetReadChunkResult',
          expected: const <String, Object?>{
            'asset': <String, Object?>{
              'relPath': 'assets/arch.png',
              'mimeType': 'image/png',
              'byteSize': 32768,
              'sha256':
                  'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
            },
            'offset': 0,
            'chunkBytes': 4,
            'dataBase64': 'AQIDBA==',
            'hasMore': true,
            'nextOffset': 4,
            'notModified': false,
          },
          fromJson: KbAssetReadChunkResult.fromJson,
          toJson: (v) => v.toJson(),
        );
      },
    );
    test(
      'Bot models apply schema defaults when optional fields are omitted',
      () {
        final notify = BotNotifyPolicy.fromJson(const <String, Object?>{});
        expect(notify.needsYou, isTrue);
        expect(notify.failures, isTrue);
        expect(notify.taskComplete, isFalse);
        expect(notify.desktopSuppressSecs, equals(30));
        expect(notify.mobileCascadeSecs, equals(60));
        expect(notify, equals(const BotNotifyPolicy()));

        final create = BotCreateParams.fromJson(const <String, Object?>{
          'name': 'Ops Bot',
          'defaultAgentId': 'claude',
        });
        expect(create.title, equals(''));
        expect(create.description, equals(''));
        expect(create.avatar, equals(const BotAvatarConfig()));
        expect(create.permissionLevel, equals(BotPermissionLevel.workspace));
        expect(create.linkedProjectIds, isEmpty);

        final routine = BotRoutineUpsertParams.fromJson(const <String, Object?>{
          'botId': 'bot_01',
          'name': 'Hourly Check',
          'enabled': true,
          'triggerKind': 'cron',
          'prompt': 'Inspect CI',
        });
        expect(routine.timezone, equals('UTC'));
        expect(routine.sessionMode, equals(BotRoutineSessionMode.isolated));
        expect(routine.missedRunPolicy, equals(BotRoutineMissedPolicy.skip));
        expect(routine.skillRefs, isEmpty);
        expect(routine.agentId, isNull);
        expect(routine.instanceId, isNull);
        expect(routine.modelId, isNull);
        expect(routine.effort, isNull);
        final routineMinJson = routine.toJson();
        expect(routineMinJson.containsKey('agentId'), isFalse);
        expect(routineMinJson.containsKey('instanceId'), isFalse);
        expect(routineMinJson.containsKey('modelId'), isFalse);
        expect(routineMinJson.containsKey('effort'), isFalse);

        final routineWithModel =
            BotRoutineUpsertParams.fromJson(const <String, Object?>{
              'botId': 'bot_01',
              'name': 'Hourly Check',
              'enabled': true,
              'triggerKind': 'cron',
              'agentId': 'codex',
              'instanceId': 'codex-work',
              'modelId': 'gpt-5.3-codex',
              'effort': 'high',
              'prompt': 'Inspect CI',
            });
        expect(routineWithModel.agentId, equals('codex'));
        expect(routineWithModel.instanceId, equals('codex-work'));
        expect(routineWithModel.modelId, equals('gpt-5.3-codex'));
        expect(routineWithModel.effort, equals('high'));
        expect(
          BotRoutineUpsertParams.fromJson(routineWithModel.toJson()),
          equals(routineWithModel),
        );

        final summaryLegacy =
            BotRoutineSummary.fromJson(const <String, Object?>{
              'id': 'rtn_01',
              'botId': 'bot_01',
              'hostId': 'host_local',
              'name': 'Hourly Check',
              'enabled': true,
              'triggerKind': 'cron',
              'timezone': 'UTC',
              'sessionMode': 'isolated',
              'prompt': 'Inspect CI',
              'missedRunPolicy': 'skip',
              'consecutiveFailures': 0,
              'updatedAt': '2026-12-09T00:00:00Z',
            });
        expect(summaryLegacy.agentId, isNull);
        expect(summaryLegacy.instanceId, isNull);
        expect(summaryLegacy.modelId, isNull);
        expect(summaryLegacy.effort, isNull);
        final summaryLegacyJson = summaryLegacy.toJson();
        expect(summaryLegacyJson.containsKey('agentId'), isFalse);
        expect(summaryLegacyJson.containsKey('instanceId'), isFalse);
        expect(summaryLegacyJson.containsKey('modelId'), isFalse);
        expect(summaryLegacyJson.containsKey('effort'), isFalse);

        final summaryWithModelA = BotRoutineSummary.fromJson(<String, Object?>{
          ...summaryLegacyJson,
          'agentId': 'codex',
          'instanceId': 'codex-work',
          'modelId': 'gpt-5.3-codex',
          'effort': 'high',
        });
        final summaryWithModelB = BotRoutineSummary.fromJson(
          summaryWithModelA.toJson(),
        );
        expect(summaryWithModelB, equals(summaryWithModelA));
        expect(summaryWithModelB.hashCode, equals(summaryWithModelA.hashCode));
        expect(summaryWithModelB, isNot(equals(summaryLegacy)));

        final question = BotItemQuestion.fromJson(const <String, Object?>{
          'prompt': 'Proceed with release?',
        });
        expect(question.options, isEmpty);
        expect(question.recommendedIndex, isNull);
        expect(question.allowFreeText, isTrue);
      },
    );
  });

  group('relay-v1.json cross-language contract', () {
    late Map<String, Object?> fixture;

    setUpAll(() {
      fixture = _loadJsonFixture('relay-v1.json');
    });

    test('relay constants and /healthz payload match RelayConstants', () {
      expect(fixture['version'], equals(RelayConstants.protocolVersion));

      final constants = _asMap(fixture['constants']);
      expect(constants['wsPath'], equals(RelayConstants.wsPath));
      expect(constants['healthzPath'], equals(RelayConstants.healthPath));
      expect(
        constants['defaultHeartbeatSeconds'],
        equals(RelayConstants.heartbeatSeconds),
      );
      expect(
        constants['controlTimeoutSeconds'],
        equals(RelayConstants.firstFrameTimeoutSecs),
      );
      expect(
        constants['maxControlBytes'],
        equals(RelayConstants.maxControlFrameBytes),
      );
      expect(
        constants['maxCiphertextBytes'],
        equals(ProtocolConstants.maxNoiseCiphertextBytes),
      );
      expect(
        constants['sessionPrefixBytes'],
        equals(RelayConstants.sessionPrefixBytes),
      );
      expect(
        constants['maxHostBinaryBytes'],
        equals(RelayConstants.maxHostBinaryFrameBytes),
      );
      expect(
        constants['maxPeersPerHost'],
        equals(RelayConstants.maxPeersPerHost),
      );
      expect(
        constants['maxWatchersPerHost'],
        equals(RelayConstants.maxWatchersPerHost),
      );

      _expectRoundtrip<RelayHealthResponse>(
        name: 'healthz',
        expected: _asMap(fixture['healthz']),
        fromJson: RelayHealthResponse.fromJson,
        toJson: (v) => v.toJson(),
      );
    });

    test(
      'all clientInitFrames, hostControlFrames, and serverFrames roundtrip identically',
      () {
        final groups = <String>[
          'clientInitFrames',
          'hostControlFrames',
          'serverFrames',
        ];
        var totalChecked = 0;

        for (final groupName in groups) {
          for (final entry in _asList(fixture[groupName])) {
            final map = _asMap(entry);
            final name = '$groupName/${map['name'] as String}';
            final frame = _asMap(map['frame']);

            _expectRoundtrip<RelayControlFrame>(
              name: name,
              expected: frame,
              fromJson: RelayControlFrame.fromJson,
              toJson: (v) => v.toJson(),
            );
            final parsed = RelayControlFrame.fromJson(frame);
            expect(
              parsed,
              isNot(isA<RelayControlFrameUnknown>()),
              reason: name,
            );
            totalChecked++;
          }
        }

        expect(totalChecked, greaterThanOrEqualTo(30));
      },
    );

    test(
      'forwardCompatibleFrames ignore unknown fields and apply empty list defaults',
      () {
        final cases = _asList(fixture['forwardCompatibleFrames']);
        expect(cases, hasLength(2));

        final probeRaw = _asMap(_asMap(cases[0])['raw']);
        final probe = RelayControlFrame.fromJson(probeRaw);
        expect(probe, isA<RelayControlFrameProbe>());
        expect(
          (probe as RelayControlFrameProbe).token,
          equals('demo-relay-token'),
        );
        expect(probe.toJson().containsKey('futureField'), isFalse);

        final hostRaw = _asMap(_asMap(cases[1])['raw']);
        final host = RelayControlFrame.fromJson(hostRaw);
        expect(host, isA<RelayControlFrameHost>());
        expect((host as RelayControlFrameHost).capabilities, isEmpty);
        expect(host.toJson().containsKey('capabilities'), isFalse);
      },
    );
  });
}
