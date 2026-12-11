import XCTest

@testable import Runner

final class RunnerTests: XCTestCase {
  private let tap = ["hostId": "test-host", "threadId": "archived-thread", "event": "run_completed"]
  private let deliveredAt = Date(timeIntervalSince1970: 1_000)

  func testColdTapIsAvailableAfterFlutterEngineInitialization() {
    var buffer = NotificationTapBuffer()
    let delivery = NotificationTapBuffer.Delivery(requestID: "cold", date: deliveredAt)

    XCTAssertNil(buffer.receive(["pigcode": tap], delivery: delivery))
    buffer.prepareForFlutterEngine()

    XCTAssertEqual(buffer.takeInitialTap(), tap)
    XCTAssertNil(buffer.takeInitialTap())
  }

  func testWarmNotificationsForTheSameThreadAreEachDelivered() {
    var buffer = NotificationTapBuffer()
    let first = NotificationTapBuffer.Delivery(requestID: "thread", date: deliveredAt)
    let second = NotificationTapBuffer.Delivery(
      requestID: "thread",
      date: deliveredAt.addingTimeInterval(1)
    )

    XCTAssertNil(buffer.takeInitialTap())

    XCTAssertEqual(buffer.receive(["pigcode": tap], delivery: first), tap)
    XCTAssertNil(buffer.receive(["pigcode": tap], delivery: first))
    XCTAssertEqual(buffer.receive(["pigcode": tap], delivery: second), tap)
  }

  func testSceneAndNotificationDelegateDoNotDeliverTheSameTapTwice() {
    var buffer = NotificationTapBuffer()
    let delivery = NotificationTapBuffer.Delivery(requestID: "same-response", date: deliveredAt)

    XCTAssertNil(buffer.receive(["pigcode": tap], delivery: delivery))
    XCTAssertEqual(buffer.takeInitialTap(), tap)
    XCTAssertNil(buffer.receive(["pigcode": tap], delivery: delivery))
  }
}
