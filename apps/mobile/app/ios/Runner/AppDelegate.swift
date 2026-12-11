import Flutter
import UIKit
import UserNotifications

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  private let apnsChannelName = "com.pigcode.mobile/apns"
  private var apnsChannel: FlutterMethodChannel?
  private var isDartReady = false
  private var cachedDeviceToken: String?
  private var notificationTaps = NotificationTapBuffer()

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    UNUserNotificationCenter.current().delegate = self
    if let remoteNotification =
      launchOptions?[.remoteNotification] as? [AnyHashable: Any]
    {
      forwardNotificationTap(remoteNotification)
    }
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let channel = FlutterMethodChannel(
      name: apnsChannelName,
      binaryMessenger: engineBridge.applicationRegistrar.messenger()
    )
    apnsChannel = channel
    isDartReady = false
    notificationTaps.prepareForFlutterEngine()
    channel.setMethodCallHandler { [weak self] call, result in
      self?.handleApnsMethodCall(call, result: result)
    }
  }

  private func handleApnsMethodCall(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "requestPermissionAndRegister":
      isDartReady = true
      UNUserNotificationCenter.current().requestAuthorization(
        options: [.alert, .badge, .sound]
      ) { [weak self] granted, error in
        DispatchQueue.main.async {
          if let error = error {
            result(
              FlutterError(
                code: "APNS_PERMISSION_ERROR",
                message: error.localizedDescription,
                details: nil
              )
            )
            return
          }
          if granted {
            UIApplication.shared.registerForRemoteNotifications()
          }
          result([
            "granted": granted,
            "environment": self?.currentApnsEnvironment() ?? "production",
            "bundleId": Bundle.main.bundleIdentifier ?? "",
            "token": self?.cachedDeviceToken as Any,
          ])
        }
      }
    case "unregister":
      DispatchQueue.main.async {
        UIApplication.shared.unregisterForRemoteNotifications()
        self.cachedDeviceToken = nil
        result(true)
      }
    case "getInitialNotificationTap":
      isDartReady = true
      result(notificationTaps.takeInitialTap())
      if let token = cachedDeviceToken {
        DispatchQueue.main.async { [weak self] in
          guard let self = self, self.isDartReady else { return }
          self.apnsChannel?.invokeMethod("onToken", arguments: [
            "token": token,
            "environment": self.currentApnsEnvironment(),
            "bundleId": Bundle.main.bundleIdentifier ?? "",
          ])
        }
      }
    case "getStatus":
      isDartReady = true
      UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
        DispatchQueue.main.async {
          let isEphemeral: Bool
          if #available(iOS 14.0, *) {
            isEphemeral = settings.authorizationStatus == .ephemeral
          } else {
            isEphemeral = false
          }
          let granted =
            settings.authorizationStatus == .authorized
            || settings.authorizationStatus == .provisional
            || isEphemeral
          if granted {
            UIApplication.shared.registerForRemoteNotifications()
          }
          result([
            "granted": granted,
            "environment": self?.currentApnsEnvironment() ?? "production",
            "bundleId": Bundle.main.bundleIdentifier ?? "",
            "token": self?.cachedDeviceToken as Any,
          ])
        }
      }
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  override func application(
    _ application: UIApplication,
    didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
  ) {
    let hexToken = deviceToken.map { String(format: "%02x", $0) }.joined()
    cachedDeviceToken = hexToken
    if isDartReady {
      apnsChannel?.invokeMethod("onToken", arguments: [
        "token": hexToken,
        "environment": currentApnsEnvironment(),
        "bundleId": Bundle.main.bundleIdentifier ?? "",
      ])
    }
    super.application(application, didRegisterForRemoteNotificationsWithDeviceToken: deviceToken)
  }

  override func application(
    _ application: UIApplication,
    didFailToRegisterForRemoteNotificationsWithError error: Error
  ) {
    if isDartReady {
      apnsChannel?.invokeMethod("onRegistrationError", arguments: [
        "message": error.localizedDescription,
      ])
    }
    super.application(application, didFailToRegisterForRemoteNotificationsWithError: error)
  }

  override func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    willPresent notification: UNNotification,
    withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
  ) {
    if #available(iOS 14.0, *) {
      completionHandler([.banner, .list, .sound, .badge])
    } else {
      completionHandler([.alert, .sound, .badge])
    }
  }

  override func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    didReceive response: UNNotificationResponse,
    withCompletionHandler completionHandler: @escaping () -> Void
  ) {
    DispatchQueue.main.async {
      self.forwardNotificationResponse(response)
      completionHandler()
    }
  }

  func forwardNotificationResponse(_ response: UNNotificationResponse) {
    let notification = response.notification
    let request = notification.request
    forwardNotificationTap(
      request.content.userInfo,
      delivery: .init(requestID: request.identifier, date: notification.date)
    )
  }

  private func forwardNotificationTap(
    _ userInfo: [AnyHashable: Any],
    delivery: NotificationTapBuffer.Delivery? = nil
  ) {
    if let tap = notificationTaps.receive(userInfo, delivery: delivery) {
      apnsChannel?.invokeMethod("onNotificationTap", arguments: tap)
    }
  }

  private func currentApnsEnvironment() -> String {
    #if DEBUG
      return "sandbox"
    #else
      return "production"
    #endif
  }
}

/// Buffers a notification tap until Dart subscribes and reads the initial tap.
struct NotificationTapBuffer {
  struct Delivery: Equatable {
    let requestID: String
    // APNs can reuse the request ID for later notifications about the same thread.
    let date: Date
  }

  private var initialTap: [String: String]?
  private var lastDelivery: Delivery?
  private var flutterReady = false

  mutating func prepareForFlutterEngine() {
    flutterReady = false
  }

  mutating func takeInitialTap() -> [String: String]? {
    flutterReady = true
    let tap = initialTap
    initialTap = nil
    return tap
  }

  /// Returns a tap for immediate Flutter delivery, or holds it for the initial read.
  mutating func receive(
    _ userInfo: [AnyHashable: Any],
    delivery: Delivery? = nil
  ) -> [String: String]? {
    guard let tap = extractPigcodePayload(from: userInfo) else { return nil }
    if let delivery {
      guard delivery != lastDelivery else { return nil }
      lastDelivery = delivery
    }
    if flutterReady {
      return tap
    }
    initialTap = tap
    return nil
  }

  private func extractPigcodePayload(from userInfo: [AnyHashable: Any]) -> [String: String]? {
    let source: [AnyHashable: Any]
    if let nested = userInfo["pigcode"] as? [AnyHashable: Any] {
      source = nested
    } else {
      source = userInfo
    }

    var result: [String: String] = [:]
    for key in ["hostId", "threadId", "runId", "requestId", "event"] {
      if let value = source[key] as? String, !value.isEmpty {
        result[key] = value
      }
    }
    if result["hostId"] == nil && result["threadId"] == nil {
      return nil
    }
    return result
  }
}
