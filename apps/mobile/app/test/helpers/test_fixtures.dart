import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_mobile/state/host_profiles.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// Deterministic fixed timestamps & fixtures shared across unit & widget tests.
final DateTime fixedTestNow = DateTime.utc(2026, 11, 30, 12, 0, 0);

/// Deterministic 32-byte X25519 keypair for a test Host.
Future<NoiseStaticKeyPair> testHostKeyPair({int seedByte = 7}) {
  final seed = Uint8List.fromList(List<int>.filled(32, seedByte));
  return NoiseStaticKeyPair.fromPrivateKeyBytes(seed);
}

/// Builds a canonical 43-char base64url 32-byte secret string for pairing payloads.
String testPairingSecret({int seedByte = 42}) {
  return encodeBase64Url32(List<int>.filled(32, seedByte));
}

/// Builds a valid [MobilePairPayload] JSON string targeting [hostKeyPair].
MobilePairPayload buildTestMobilePairPayload({
  required NoiseStaticKeyPair hostKeyPair,
  String hostName = 'MacBook Pro 主机',
  String relayUrl = 'wss://relay.example.com/ws/v1/connect',
  String relayToken = 'test-relay-token-001',
  int? expiresAtMs,
}) {
  return MobilePairPayload(
    relayUrl: relayUrl,
    relayToken: relayToken,
    hostKey: hostKeyPair.publicKeyBase64Url,
    hostName: hostName,
    secret: testPairingSecret(),
    expiresAt:
        expiresAtMs ??
        fixedTestNow.add(const Duration(minutes: 3)).millisecondsSinceEpoch,
  );
}

String buildTestMobilePairJson({
  required NoiseStaticKeyPair hostKeyPair,
  String hostName = 'MacBook Pro 主机',
  String relayUrl = 'wss://relay.example.com/ws/v1/connect',
  String relayToken = 'test-relay-token-001',
  int? expiresAtMs,
}) {
  return jsonEncode(
    buildTestMobilePairPayload(
      hostKeyPair: hostKeyPair,
      hostName: hostName,
      relayUrl: relayUrl,
      relayToken: relayToken,
      expiresAtMs: expiresAtMs,
    ).toJson(),
  );
}

Future<HostProfile> buildTestHostProfile({
  required NoiseStaticKeyPair hostKeyPair,
  String hostName = 'MacBook Pro 主机',
  String relayUrl = 'wss://relay.example.com/ws/v1/connect',
  String relayToken = 'test-relay-token-001',
  List<String> lanAddresses = const <String>['ws://192.168.1.20:39871/ws'],
  bool revoked = false,
}) async {
  final hostId = await hostKeyPair.fingerprintHex();
  return HostProfile(
    hostId: hostId,
    hostName: hostName,
    hostPublicKey: hostKeyPair.publicKeyBase64Url,
    relayUrl: relayUrl,
    relayToken: relayToken,
    relayRevision: 'rev-001',
    lanAddresses: lanAddresses,
    pairedAt: fixedTestNow.toIso8601String(),
    deviceId:
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    revoked: revoked,
  );
}

ProjectSummary buildTestProject({
  required String id,
  required String name,
  String? rootPath,
}) {
  return ProjectSummary(
    id: id,
    name: name,
    rootPath: rootPath,
    createdAt: fixedTestNow.toIso8601String(),
  );
}

ThreadSummary buildTestThread({
  required String id,
  required String hostId,
  required String projectId,
  required String title,
  ThreadStatus status = ThreadStatus.idle,
  bool pinned = false,
  bool archived = false,
  bool unread = false,
  int readSeq = 0,
  int latestSeq = 0,
  PendingRequestKind? pendingKind,
  String? updatedAt,
}) {
  return ThreadSummary(
    id: id,
    hostId: hostId,
    projectId: projectId,
    title: title,
    status: status,
    pinned: pinned,
    archived: archived,
    unread: unread,
    readSeq: readSeq,
    latestSeq: latestSeq,
    defaultAgentId: 'claude',
    defaultInstanceId: 'claude-default',
    permissionMode: PermissionMode.fullAccess,
    planMode: false,
    pendingKind: pendingKind,
    updatedAt: updatedAt ?? fixedTestNow.toIso8601String(),
  );
}

ThreadDraftOptionsResult buildTestDraftOptions() {
  return const ThreadDraftOptionsResult(
    defaultInstanceId: 'claude-default',
    instances: <AgentInstanceOption>[
      AgentInstanceOption(
        id: 'claude-default',
        agentId: 'claude',
        displayName: 'Claude Code',
        available: true,
        enabled: true,
        defaultModelId: 'claude-sonnet-4-5',
        supportsPlanMode: true,
        models: <AgentModelOption>[
          AgentModelOption(id: 'claude-sonnet-4-5', displayName: 'Sonnet 4.5'),
          AgentModelOption(id: 'claude-opus-4-5', displayName: 'Opus 4.5'),
        ],
        supportedPermissionModes: <PermissionMode>[
          PermissionMode.fullAccess,
          PermissionMode.autoAcceptEdits,
          PermissionMode.approvalRequired,
        ],
      ),
      AgentInstanceOption(
        id: 'acp-codex',
        agentId: 'codex',
        displayName: 'Codex ACP',
        available: true,
        defaultModelId: 'gpt-5-codex',
        supportsPlanMode: false,
        models: <AgentModelOption>[
          AgentModelOption(id: 'gpt-5-codex', displayName: 'GPT-5 Codex'),
        ],
        supportedPermissionModes: <PermissionMode>[
          PermissionMode.fullAccess,
          PermissionMode.approvalRequired,
        ],
      ),
    ],
  );
}
