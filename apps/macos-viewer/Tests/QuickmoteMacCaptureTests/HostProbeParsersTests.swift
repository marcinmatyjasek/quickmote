import XCTest
@testable import QuickmoteMacCaptureCore

final class HostProbeParsersTests: XCTestCase {
    func testParsesFileVaultStatus() {
        XCTAssertEqual(HostProbeParsers.parseFileVaultStatus("FileVault is On.\n"), true)
        XCTAssertEqual(HostProbeParsers.parseFileVaultStatus("FileVault is Off.\n"), false)
        XCTAssertNil(HostProbeParsers.parseFileVaultStatus("Unable to determine status"))
    }

    func testParsesWakeOnNetworkFromPmsetOutput() {
        let pmsetOn = """
        System-wide power settings:
        Currently in use:
         standby              1
         womp                 1
         networkoversleep     0
        """
        XCTAssertEqual(HostProbeParsers.parseWakeOnNetwork(pmsetOn), true)

        let pmsetOff = """
        System-wide power settings:
         womp                 0
        """
        XCTAssertEqual(HostProbeParsers.parseWakeOnNetwork(pmsetOff), false)

        XCTAssertNil(HostProbeParsers.parseWakeOnNetwork("standby 1\n"))
    }

    func testComputesMedianLatency() {
        XCTAssertNil(HostProbeParsers.medianMs([]))
        XCTAssertEqual(HostProbeParsers.medianMs([4.5]), 4.5)
        XCTAssertEqual(HostProbeParsers.medianMs([10.0, 2.0, 6.0]), 6.0)
        XCTAssertEqual(HostProbeParsers.medianMs([10.0, 2.0, 4.0, 6.0]), 5.0)
    }

    func testSelfTestPasses() throws {
        try MacCaptureSelfTest.run()
    }
}
