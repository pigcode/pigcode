import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:uuid/uuid.dart';

import '../core/apns_bridge.dart';
import '../core/connection_driver.dart';
import '../core/formatters.dart';
import '../core/image_attachment_picker.dart';
import '../core/qr_scanner_widget.dart';
import '../core/secure_store.dart';

export 'approval.dart';
export 'bots.dart';
export 'bots_inbox.dart';
export 'connection.dart';
export 'host_profiles.dart';
export 'kb.dart';
export 'push.dart';
export 'sidebar.dart';
export 'terminal.dart';
export 'thread.dart';

/// Injectable secure storage provider (override with in-memory store in tests).
final Provider<KeyValueSecureStore> secureStoreProvider =
    Provider<KeyValueSecureStore>((ref) => FlutterSecureKeyValueStore());

/// Injectable connection driver & `relay.watch` factory provider.
final Provider<HostConnectionDriverFactory> connectionDriverFactoryProvider =
    Provider<HostConnectionDriverFactory>(
      (ref) => const SecureLinkDriverFactory(),
    );

/// Injectable QR scanner widget builder (override in widget tests).
final Provider<QrScannerViewBuilder> qrScannerBuilderProvider =
    Provider<QrScannerViewBuilder>((ref) => defaultQrScannerBuilder);

/// Injectable image attachment picker (override in widget/state tests).
final Provider<ImageAttachmentPicker> imageAttachmentPickerProvider =
    Provider<ImageAttachmentPicker>((ref) => PlatformImageAttachmentPicker());

/// Injectable native iOS APNs platform bridge (override in widget/state tests).
final Provider<ApnsPlatformBridge> apnsBridgeProvider =
    Provider<ApnsPlatformBridge>((ref) {
      final bridge = MethodChannelApnsBridge();
      ref.onDispose(bridge.dispose);
      return bridge;
    });

/// Injectable idempotent UUID v4 generator for `commandId` fields.
final Provider<String Function()> uuidGeneratorProvider =
    Provider<String Function()>((ref) {
      const uuid = Uuid();
      return uuid.v4;
    });

/// Injectable wall-clock provider for deterministic expiry and timestamps.
final Provider<DateTime Function()> clockProvider =
    Provider<DateTime Function()>((ref) => DateTime.now);

/// Whether insecure `ws://127.0.0.1` loopback Relay URLs are accepted.
///
/// MUST remain `false` in production; in debug builds only, passing
/// `--dart-define=PIGCODE_ALLOW_INSECURE_LOOPBACK=true` enables local simulator testing.
final Provider<bool> allowInsecureLoopbackProvider = Provider<bool>(
  (ref) =>
      kDebugMode &&
      const bool.fromEnvironment('PIGCODE_ALLOW_INSECURE_LOOPBACK'),
);

/// Mobile platform reported in Noise IK `device.pair` / `device.updateRelay`.
final Provider<DevicePlatform> devicePlatformProvider =
    Provider<DevicePlatform>((ref) => detectMobilePlatform());

/// Default mobile device display name reported during pairing.
final Provider<String> deviceNameProvider = Provider<String>(
  (ref) => defaultMobileDeviceName(),
);

/// Base reconnect backoff delay for paired host automatic reconnection.
final Provider<Duration> reconnectBaseDelayProvider = Provider<Duration>(
  (ref) => const Duration(seconds: 2),
);

/// Whether the Knowledge Base workspace & Thread ↔ KB integration points are
/// enabled in this build (enabled by default since Slice 7; override via
/// `--dart-define=PIGCODE_ENABLE_KB=false` or provider override in tests).
final Provider<bool> kbFeatureEnabledProvider = Provider<bool>(
  (ref) =>
      const bool.fromEnvironment('PIGCODE_ENABLE_KB', defaultValue: true) ||
      const bool.fromEnvironment('PIGCODE_KB_INITIAL', defaultValue: false),
);
