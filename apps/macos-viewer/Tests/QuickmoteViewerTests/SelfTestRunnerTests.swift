import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class SelfTestRunnerTests: XCTestCase {
    func testSelfTestPassesAndEmitsExpectedJsonContract() throws {
        let report = SelfTestRunner.run()

        XCTAssertEqual(report.status, "PASS")
        XCTAssertGreaterThanOrEqual(report.framesVerified, 2)
        XCTAssertEqual(report.languages, ["en", "pl"])
        XCTAssertTrue(report.cgimageVerified)
        XCTAssertGreaterThanOrEqual(report.renderP50Ms, 0.0)
        XCTAssertNil(report.error)

        let jsonString = try SelfTestRunner.encodeReportJSON(report)
        let decoded = try JSONDecoder().decode(SelfTestReport.self, from: Data(jsonString.utf8))
        XCTAssertEqual(decoded, report)
        XCTAssertTrue(jsonString.contains(#""status":"PASS""#))
        XCTAssertTrue(jsonString.contains(#""frames_verified":"#))
        XCTAssertTrue(jsonString.contains(#""languages":["en","pl"]"#))
    }
}
