import Flutter
import UIKit
import UserNotifications

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  private let apnsChannelName = "com.pigcode.mobile/apns"
  private var apnsChannel: FlutterMethodChannel?
  private var isDartReady = false
  private var cachedDeviceToken: String?
  private var pendingNotificationTap: [String: String]?

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    UNUserNotificationCenter.current().delegate = self
    if let remoteNotification =
      launchOptions?[.remoteNotification] as? [AnyHashable: Any],
      let payload = extractPigcodePayload(from: remoteNotification)
    {
      pendingNotificationTap = payload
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
      let tap = pendingNotificationTap
      pendingNotificationTap = nil
      result(tap)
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
    let userInfo = response.notification.request.content.userInfo
    if let payload = extractPigcodePayload(from: userInfo) {
      if isDartReady, let channel = apnsChannel {
        channel.invokeMethod("onNotificationTap", arguments: payload)
      } else {
        pendingNotificationTap = payload
      }
    }
    completionHandler()
  }

  private func currentApnsEnvironment() -> String {
    #if DEBUG
      return "sandbox"
    #else
      return "production"
    #endif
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
