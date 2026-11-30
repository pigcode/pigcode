/// Pure Dart transport layer for Pigcode Mobile:
/// - `Noise_IK_25519_ChaChaPoly_SHA256` handshake and transport (`src/noise.dart`)
/// - Bidirectional 9-byte 64 KiB fragmentation and reassembly (`src/framing.dart`)
/// - Relay v1 `probe` / `peer` / `watch` client (`src/relay_client.dart`)
/// - LAN 220ms race + Relay fallback, hot switching, and 5-stage pairing (`src/secure_link.dart`)
/// - Asynchronous full-duplex JSON-RPC 2.0 client (`src/rpc_client.dart`)
library;

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

export 'package:pigcode_protocol_dart/pigcode_protocol.dart';

export 'src/framing.dart';
export 'src/noise.dart';
export 'src/relay_client.dart';
export 'src/rpc_client.dart';
export 'src/secure_link.dart';

/// Protocol major version targeted by the transport layer.
const int transportProtocolVersion = ProtocolConstants.protocolVersion;
