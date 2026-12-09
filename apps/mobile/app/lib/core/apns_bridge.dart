import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// APNs device token update emitted by the native iOS layer.
final class ApnsTokenEvent {
  const ApnsTokenEvent({
    required this.deviceToken,
    required this.environment,
    this.bundleId,
  });

  final String deviceToken;
  final RelayApnsEnvironment environment;
  final String? bundleId;
}

/// Deep-link payload extracted when the user taps an APNs notification.
final class ApnsNotificationTap {
  const ApnsNotificationTap({
    this.hostId,
    this.threadId,
    this.runId,
    this.requestId,
    this.event,
  });

  factory ApnsNotificationTap.fromMap(Map<Object?, Object?> raw) {
    String? readOpt(String key) {
      final value = raw[key];
      if (value is String && value.trim().isNotEmpty) {
        return value.trim();
      }
      return null;
    }

    return ApnsNotificationTap(
      hostId: readOpt('hostId'),
      threadId: readOpt('threadId'),
      runId: readOpt('runId'),
      requestId: readOpt('requestId'),
      event: readOpt('event'),
    );
  }

  final HostId? hostId;
  final ThreadId? threadId;
  final RunId? runId;
  final RequestId? requestId;
  final String? event;

  bool get hasTarget =>
      (hostId != null && hostId!.isNotEmpty) ||
      (threadId != null && threadId!.isNotEmpty) ||
      (requestId != null && requestId!.isNotEmpty);
}

/// Result returned when requesting APNs notification permissions from iOS.
final class ApnsPermissionResult {
  const ApnsPermissionResult({
    required this.granted,
    required this.supported,
    required this.environment,
    this.bundleId,
    this.cachedToken,
    this.message,
  });

  final bool granted;
  final bool supported;
  final RelayApnsEnvironment environment;
  final String? bundleId;
  final String? cachedToken;
  final String? message;
}

/// Injectable platform boundary for iOS APNs registration and notification taps.
abstract interface class ApnsPlatformBridge {
  bool get isSupported;

  Stream<ApnsTokenEvent> get tokenUpdates;

  Stream<String> get registrationErrors;

  Stream<ApnsNotificationTap> get notificationTaps;

  Future<ApnsPermissionResult> requestPermissionAndRegister();

  /// Checks current notification authorization without prompting and refreshes
  /// `registerForRemoteNotifications` on iOS when already authorized (for cold
  /// restarts with persisted APNs preferences).
  Future<ApnsPermissionResult> refreshRegistrationIfAuthorized();

  Future<void> unregister();

  Future<ApnsNotificationTap?> getInitialNotificationTap();

  void dispose();
}

/// Production [ApnsPlatformBridge] communicating with `ios/Runner/AppDelegate.swift`
/// over `MethodChannel('com.pigcode.mobile/apns')`, degrading gracefully on
/// non-iOS platforms and simulators.
final class MethodChannelApnsBridge implements ApnsPlatformBridge {
  MethodChannelApnsBridge({MethodChannel? channel, bool? supportedOverride})
    : _channel = channel ?? const MethodChannel(channelName),
      isSupportedOverride = supportedOverride {
    _channel.setMethodCallHandler(_handleNativeCall);
  }

  static const String channelName = 'com.pigcode.mobile/apns';

  final MethodChannel _channel;
  final bool? isSupportedOverride;

  final StreamController<ApnsTokenEvent> _tokenController =
      StreamController<ApnsTokenEvent>.broadcast();
  final StreamController<String> _errorController =
      StreamController<String>.broadcast();
  final StreamController<ApnsNotificationTap> _tapController =
      StreamController<ApnsNotificationTap>.broadcast();

  bool _disposed = false;

  @override
  bool get isSupported => isSupportedOverride ?? (!kIsWeb && Platform.isIOS);

  @override
  Stream<ApnsTokenEvent> get tokenUpdates => _tokenController.stream;

  @override
  Stream<String> get registrationErrors => _errorController.stream;

  @override
  Stream<ApnsNotificationTap> get notificationTaps => _tapController.stream;

  RelayApnsEnvironment _defaultEnvironment() => kDebugMode
      ? RelayApnsEnvironment.sandbox
      : RelayApnsEnvironment.production;

  RelayApnsEnvironment _parseEnvironment(Object? raw) {
    if (raw is String && raw.trim().isNotEmpty) {
      final parsed = RelayApnsEnvironment.fromJson(raw.trim());
      if (parsed != RelayApnsEnvironment.unknown) {
        return parsed;
      }
    }
    return _defaultEnvironment();
  }

  Future<void> _handleNativeCall(MethodCall call) async {
    if (_disposed) {
      return;
    }
    switch (call.method) {
      case 'onToken':
        final args = call.arguments;
        if (args is Map<Object?, Object?>) {
          final token = args['token'];
          if (token is String && token.trim().isNotEmpty) {
            final bundle = args['bundleId'];
            _tokenController.add(
              ApnsTokenEvent(
                deviceToken: token.trim(),
                environment: _parseEnvironment(args['environment']),
                bundleId: bundle is String && bundle.trim().isNotEmpty
                    ? bundle.trim()
                    : null,
              ),
            );
          }
        }
      case 'onRegistrationError':
        final args = call.arguments;
        final msg = args is Map<Object?, Object?> && args['message'] is String
            ? (args['message']! as String).trim()
            : 'APNs 注册失败';
        if (msg.isNotEmpty) {
          _errorController.add(msg);
        }
      case 'onNotificationTap':
        final args = call.arguments;
        if (args is Map<Object?, Object?>) {
          final tap = ApnsNotificationTap.fromMap(args);
          if (tap.hasTarget) {
            _tapController.add(tap);
          }
        }
    }
  }

  @override
  Future<ApnsPermissionResult> requestPermissionAndRegister() async {
    if (!isSupported) {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: _defaultEnvironment(),
        message: '当前设备暂不支持 APNs 离线推送（仅 iOS 真机可用）。',
      );
    }
    try {
      final raw = await _channel.invokeMethod<Object?>(
        'requestPermissionAndRegister',
      );
      if (raw is Map<Object?, Object?>) {
        final granted = raw['granted'] == true;
        final token = raw['token'];
        final bundle = raw['bundleId'];
        return ApnsPermissionResult(
          granted: granted,
          supported: true,
          environment: _parseEnvironment(raw['environment']),
          bundleId: bundle is String && bundle.trim().isNotEmpty
              ? bundle.trim()
              : null,
          cachedToken: token is String && token.trim().isNotEmpty
              ? token.trim()
              : null,
        );
      }
      return ApnsPermissionResult(
        granted: false,
        supported: true,
        environment: _defaultEnvironment(),
        message: '未能获取通知权限状态。',
      );
    } on MissingPluginException {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: _defaultEnvironment(),
        message: '当前运行环境未启用原生 APNs 通道。',
      );
    } on PlatformException catch (err) {
      return ApnsPermissionResult(
        granted: false,
        supported: true,
        environment: _defaultEnvironment(),
        message: err.message ?? '请求系统通知权限失败。',
      );
    }
  }

  @override
  Future<ApnsPermissionResult> refreshRegistrationIfAuthorized() async {
    if (!isSupported) {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: _defaultEnvironment(),
      );
    }
    try {
      final raw = await _channel.invokeMethod<Object?>('getStatus');
      if (raw is Map<Object?, Object?>) {
        final granted = raw['granted'] == true;
        final token = raw['token'];
        final bundle = raw['bundleId'];
        return ApnsPermissionResult(
          granted: granted,
          supported: true,
          environment: _parseEnvironment(raw['environment']),
          bundleId: bundle is String && bundle.trim().isNotEmpty
              ? bundle.trim()
              : null,
          cachedToken: token is String && token.trim().isNotEmpty
              ? token.trim()
              : null,
        );
      }
      return ApnsPermissionResult(
        granted: false,
        supported: true,
        environment: _defaultEnvironment(),
      );
    } on MissingPluginException {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: _defaultEnvironment(),
      );
    } on PlatformException {
      return ApnsPermissionResult(
        granted: false,
        supported: true,
        environment: _defaultEnvironment(),
      );
    }
  }

  @override
  Future<void> unregister() async {
    if (!isSupported) {
      return;
    }
    try {
      await _channel.invokeMethod<Object?>('unregister');
    } on MissingPluginException {
      // Ignore on unsupported runtimes.
    } on PlatformException {
      // Best-effort unregister.
    }
  }

  @override
  Future<ApnsNotificationTap?> getInitialNotificationTap() async {
    if (!isSupported) {
      return null;
    }
    try {
      final raw = await _channel.invokeMethod<Object?>(
        'getInitialNotificationTap',
      );
      if (raw is Map<Object?, Object?>) {
        final tap = ApnsNotificationTap.fromMap(raw);
        return tap.hasTarget ? tap : null;
      }
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
    return null;
  }

  @override
  void dispose() {
    if (_disposed) {
      return;
    }
    _disposed = true;
    _channel.setMethodCallHandler(null);
    unawaited(_tokenController.close());
    unawaited(_errorController.close());
    unawaited(_tapController.close());
  }
}
