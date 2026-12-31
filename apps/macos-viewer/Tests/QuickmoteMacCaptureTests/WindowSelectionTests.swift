import XCTest
@testable import QuickmoteMacCaptureCore

final class WindowSelectionTests: XCTestCase {
    private func makeCandidate(
        windowId: UInt32,
        ownerPid: Int32 = 42,
        bundleId: String = "com.example.TestApp",
        appName: String = "TestApp",
        title: String? = "Main Window",
        layer: Int = 0,
        isOnScreen: Bool = true,
        alpha: Double = 1.0,
        sharingState: Int = 1,
        x: Double = 100,
        y: Double = 100,
        width: Double = 800,
        height: Double = 600,
        intersectsAnyDisplay: Bool = true
    ) -> AppWindowCandidate {
        AppWindowCandidate(
            windowId: windowId,
            ownerPid: ownerPid,
            bundleIdentifier: bundleId,
            applicationName: appName,
            title: title,
            windowLayer: layer,
            isOnScreen: isOnScreen,
            alpha: alpha,
            sharingState: sharingState,
            x: x,
            y: y,
            width: width,
            height: height,
            intersectsAnyDisplay: intersectsAnyDisplay
        )
    }

    func testRejectsTinyHelpersZeroAlphaUncapturableAndOffDisplayWindows() {
        let candidates = [
            // 64x64 AppKit focus-proxy helper
            makeCandidate(windowId: 1, title: nil, isOnScreen: false, width: 64, height: 64),
            // 5120x30 menu-bar strip
            makeCandidate(windowId: 2, title: nil, isOnScreen: false, width: 5120, height: 30),
            // 0-alpha invisible cold-launch helper
            makeCandidate(windowId: 3, title: nil, isOnScreen: true, alpha: 0.0, width: 400, height: 400),
            // kCGWindowSharingNone (sharingState == 0)
            makeCandidate(windowId: 4, title: "Private", isOnScreen: true, sharingState: 0, width: 800, height: 600),
            // Non-normal window layer
            makeCandidate(windowId: 5, title: "Floating", layer: 3, isOnScreen: true, width: 800, height: 600),
            // Off-display (-5000, -5000) helper window
            makeCandidate(windowId: 6, title: nil, isOnScreen: false, x: -5000, y: -5000, width: 300, height: 300, intersectsAnyDisplay: false),
            // Quickmote's own window must never be selected
            makeCandidate(windowId: 7, bundleId: "io.quickmote.app", appName: "TestApp", title: "Quickmote"),
        ]

        XCTAssertNil(
            AppWindowSelection.selectBest(
                candidates: candidates,
                query: "com.example.TestApp",
                ownBundleIdentifier: nil
            )
        )
        XCTAssertNil(
            AppWindowSelection.selectBest(
                candidates: candidates,
                query: "TestApp",
                ownBundleIdentifier: nil
            )
        )
    }

    func testPrefersOnScreenWindowOverLargerOffSpaceWindow() {
        let offSpace = makeCandidate(
            windowId: 10,
            title: "Space 2 Doc",
            isOnScreen: false,
            width: 1920,
            height: 1080
        )
        let onScreen = makeCandidate(
            windowId: 11,
            title: "Current Space",
            isOnScreen: true,
            width: 640,
            height: 480
        )

        let selected = AppWindowSelection.selectBest(
            candidates: [offSpace, onScreen],
            query: "com.example.TestApp",
            ownBundleIdentifier: nil
        )
        XCTAssertEqual(selected?.windowId, 11)
    }

    func testTitledOffSpaceWindowBeatsLargerUntitledAppKitPhantomWindow() {
        // Real window on another macOS Space (e.g. Desktop 2) smaller than AppKit's 500x500 phantom.
        let phantom = makeCandidate(
            windowId: 20,
            title: nil,
            isOnScreen: false,
            x: 0,
            y: 940,
            width: 500,
            height: 500
        )
        let realOffSpace = makeCandidate(
            windowId: 21,
            title: "Calculator",
            isOnScreen: false,
            x: 300,
            y: 200,
            width: 320,
            height: 420
        )

        let selected = AppWindowSelection.selectBest(
            candidates: [phantom, realOffSpace],
            query: "com.example.TestApp",
            ownBundleIdentifier: nil
        )
        XCTAssertEqual(selected?.windowId, 21)
        XCTAssertEqual(selected?.hasNonEmptyTitle, true)
        XCTAssertEqual(selected?.isOnScreen, false)
    }

    func testSupportsExcludedWindowIdsAndAppSuffixQuery() {
        let first = makeCandidate(windowId: 30, title: "Splash", isOnScreen: true, width: 900, height: 600)
        let second = makeCandidate(windowId: 31, title: "Workspace", isOnScreen: true, width: 800, height: 500)

        let ranked = AppWindowSelection.filterAndRank(
            candidates: [first, second],
            query: "TestApp.app",
            excludedWindowIds: [30],
            ownBundleIdentifier: nil
        )
        XCTAssertEqual(ranked.map(\.windowId), [31])
    }

    func testSingleWindowCaptureDimensionsCapRetinaScaleAndAlignEven() {
        let cappedHevc = AppWindowSelection.singleWindowCaptureDimensions(
            frameWidth: 3000,
            frameHeight: 1500,
            scale: 2.0,
            requestedWidth: 0,
            requestedHeight: 0,
            maxDimension: 5120.0,
            requireEven: true
        )
        XCTAssertEqual(cappedHevc.width, 5120)
        XCTAssertEqual(cappedHevc.height, 2560)

        let oddWindow = AppWindowSelection.singleWindowCaptureDimensions(
            frameWidth: 641,
            frameHeight: 451,
            scale: 1.0,
            requestedWidth: 0,
            requestedHeight: 0,
            maxDimension: 4096.0,
            requireEven: true
        )
        XCTAssertEqual(oddWindow.width, 640)
        XCTAssertEqual(oddWindow.height, 450)
    }
}
