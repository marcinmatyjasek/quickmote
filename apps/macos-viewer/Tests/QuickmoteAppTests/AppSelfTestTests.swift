import XCTest
@testable import QuickmoteAppCore

final class AppSelfTestTests: XCTestCase {
    func testOfflineSelfTestPassesAndProducesExpectedMarker() {
        let result = AppSelfTest.run()
        XCTAssertTrue(result.passed, "Self-test failed: \(result.error ?? "unknown")")
        XCTAssertEqual(result.marker, "SELF_TEST_OK")
        XCTAssertGreaterThanOrEqual(result.checks.count, 4)
        XCTAssertNil(result.error)
    }
}
