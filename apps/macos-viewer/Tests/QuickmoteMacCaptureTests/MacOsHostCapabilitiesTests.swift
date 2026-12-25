import XCTest
@testable import QuickmoteMacCaptureCore

final class MacOsHostCapabilitiesTests: XCTestCase {
    func testMacOs13SupportsRemoteDesktopButGatesSeamlessAppsHost() {
        let macOs130 = MacOsHostCapabilities.forVersion(OsVersion(major: 13, minor: 0, patch: 0))
        XCTAssertTrue(macOs130.remoteDesktopSupported)
        XCTAssertFalse(macOs130.seamlessAppsHostSupported)
        XCTAssertFalse(macOs130.includeChildWindowsSupported)
        XCTAssertFalse(macOs130.ignoreShadowsSingleWindowSupported)
        XCTAssertFalse(macOs130.screenshotManagerSupported)
        XCTAssertFalse(macOs130.coreAudioProcessTapSupported)

        let macOs141 = MacOsHostCapabilities.forVersion(OsVersion(major: 14, minor: 1, patch: 2))
        XCTAssertTrue(macOs141.remoteDesktopSupported)
        XCTAssertFalse(macOs141.seamlessAppsHostSupported)
        XCTAssertFalse(macOs141.includeChildWindowsSupported)
    }

    func testMacOs142AndNewerEnablesAllSeamlessAppsHostCapabilities() {
        let macOs142 = MacOsHostCapabilities.forVersion(OsVersion(major: 14, minor: 2, patch: 0))
        XCTAssertTrue(macOs142.remoteDesktopSupported)
        XCTAssertTrue(macOs142.seamlessAppsHostSupported)
        XCTAssertTrue(macOs142.includeChildWindowsSupported)
        XCTAssertTrue(macOs142.ignoreShadowsSingleWindowSupported)
        XCTAssertTrue(macOs142.screenshotManagerSupported)
        XCTAssertTrue(macOs142.coreAudioProcessTapSupported)

        let macOs150 = MacOsHostCapabilities.forVersion(OsVersion(major: 15, minor: 0, patch: 0))
        XCTAssertTrue(macOs150.remoteDesktopSupported)
        XCTAssertTrue(macOs150.seamlessAppsHostSupported)
    }

    func testWindowIdCliOptionParsesValidAndRejectsInvalidValues() throws {
        let parsedSeparate = try MacCaptureCliOptions.parse(["--window-id", "4242", "--fps", "60"])
        XCTAssertEqual(parsedSeparate.windowId, 4242)

        let parsedInline = try MacCaptureCliOptions.parse(["--window-id=9001"])
        XCTAssertEqual(parsedInline.windowId, 9001)

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--window-id", "0"]))
        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--window-id", "abc"]))
        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--window-id"]))
    }

    func testQuickmoteOwnBundleIdIsExcludedFromWindowEnumeration() {
        XCTAssertTrue(
            MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: "io.quickmote.app",
                ownBundleIdentifier: "io.quickmote.app"
            )
        )
        XCTAssertTrue(
            MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: "io.quickmote.viewer",
                ownBundleIdentifier: "io.quickmote.app"
            )
        )
        XCTAssertTrue(
            MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: "com.custom.self",
                ownBundleIdentifier: "com.custom.self"
            )
        )
        XCTAssertFalse(
            MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: "com.apple.TextEdit",
                ownBundleIdentifier: "io.quickmote.app"
            )
        )
        XCTAssertFalse(
            MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: nil,
                ownBundleIdentifier: "io.quickmote.app"
            )
        )
    }
}
