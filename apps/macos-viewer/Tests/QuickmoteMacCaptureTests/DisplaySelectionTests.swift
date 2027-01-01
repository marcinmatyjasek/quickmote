import XCTest
@testable import QuickmoteMacCaptureCore

final class DisplaySelectionTests: XCTestCase {
    func testSelectsPrimaryDisplayByDefaultAndUsesNativeDimensions() throws {
        let displays = [
            DisplayDescriptor(displayId: 10, width: 1920, height: 1080, scaleFactor: 1.0, isPrimary: false),
            DisplayDescriptor(displayId: 20, width: 3024, height: 1964, scaleFactor: 2.0, isPrimary: true),
        ]

        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 0,
            requestedHeight: 0,
            pixelFormat: .nv12
        )

        XCTAssertEqual(plan.display.displayId, 20)
        XCTAssertEqual(plan.outputWidth, 3024)
        XCTAssertEqual(plan.outputHeight, 1964)
        XCTAssertEqual(plan.displayCount, 2)
        XCTAssertEqual(plan.pixelFormat, .nv12)
    }

    func testSelectsSpecificDisplayId() throws {
        let displays = [
            DisplayDescriptor(displayId: 10, width: 1920, height: 1080, scaleFactor: 1.0, isPrimary: false),
            DisplayDescriptor(displayId: 20, width: 2560, height: 1440, scaleFactor: 2.0, isPrimary: true),
        ]

        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: 10,
            requestedWidth: 1280,
            requestedHeight: 720,
            pixelFormat: .bgra8
        )

        XCTAssertEqual(plan.display.displayId, 10)
        XCTAssertEqual(plan.outputWidth, 1280)
        XCTAssertEqual(plan.outputHeight, 720)
        XCTAssertEqual(plan.pixelFormat, .bgra8)
    }

    func testPreservesUltrawideAspectRatioInsideRequestedBoundsWithoutBlackBars() throws {
        let displays = [
            DisplayDescriptor(displayId: 30, width: 5120, height: 1440, scaleFactor: 1.0, isPrimary: true),
        ]

        // Default 3840x2160 cap downscales 5120x1440 cleanly to 3840x1080 (exact 32:9, even NV12)
        let capPlan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 3840,
            requestedHeight: 2160,
            pixelFormat: .nv12
        )
        XCTAssertEqual(capPlan.outputWidth, 3840)
        XCTAssertEqual(capPlan.outputHeight, 1080)

        // Explicit 1280x720 fits 32:9 inside bounds as 1280x360 with zero letterboxing
        let smallPlan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 1280,
            requestedHeight: 720,
            pixelFormat: .nv12
        )
        XCTAssertEqual(smallPlan.outputWidth, 1280)
        XCTAssertEqual(smallPlan.outputHeight, 360)
    }

    func testDoesNotUpscaleSmallerDisplayToLargerBounds() throws {
        let displays = [
            DisplayDescriptor(displayId: 40, width: 3440, height: 1440, scaleFactor: 1.0, isPrimary: true),
        ]

        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 3840,
            requestedHeight: 2160,
            pixelFormat: .nv12
        )
        XCTAssertEqual(plan.outputWidth, 3440)
        XCTAssertEqual(plan.outputHeight, 1440)
    }

    func testClampsOddDimensionsToEvenForNv12() throws {
        let displays = [
            DisplayDescriptor(displayId: 1, width: 1511, height: 983, scaleFactor: 2.0, isPrimary: true),
        ]

        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 0,
            requestedHeight: 0,
            pixelFormat: .nv12
        )

        XCTAssertEqual(plan.outputWidth, 1510)
        XCTAssertEqual(plan.outputHeight, 982)
    }

    func testPreservesOddDimensionsForBgra8() throws {
        let displays = [
            DisplayDescriptor(displayId: 1, width: 1511, height: 983, scaleFactor: 1.0, isPrimary: true),
        ]

        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 0,
            requestedHeight: 0,
            pixelFormat: .bgra8
        )

        XCTAssertEqual(plan.outputWidth, 1511)
        XCTAssertEqual(plan.outputHeight, 983)
    }

    func testThrowsNoDisplayWhenListIsEmpty() {
        XCTAssertThrowsError(
            try DisplaySelection.select(
                displays: [],
                requestedDisplayId: nil,
                requestedWidth: 1280,
                requestedHeight: 720,
                pixelFormat: .nv12
            )
        ) { error in
            XCTAssertEqual(error as? DisplaySelectionError, .noDisplay)
        }
    }

    func testThrowsDisplayNotFoundWhenRequestedIdMissing() {
        let displays = [
            DisplayDescriptor(displayId: 1, width: 1920, height: 1080, scaleFactor: 1.0, isPrimary: true),
        ]

        XCTAssertThrowsError(
            try DisplaySelection.select(
                displays: displays,
                requestedDisplayId: 99,
                requestedWidth: 0,
                requestedHeight: 0,
                pixelFormat: .nv12
            )
        ) { error in
            XCTAssertEqual(error as? DisplaySelectionError, .displayNotFound(99))
        }
    }

    func testScalePercentScalesActualNativeDisplayResolutionNotBoundingBox() throws {
        // 2560x1440 display inside a 3840x2160 bounding box:
        // 75% must yield 1920x1080 and 50% must yield 1280x720 (not 2560x1440).
        let qhd = [
            DisplayDescriptor(displayId: 50, width: 2560, height: 1440, scaleFactor: 2.0, isPrimary: true),
        ]
        let qhd75 = try DisplaySelection.select(
            displays: qhd,
            requestedDisplayId: nil,
            requestedWidth: 3840,
            requestedHeight: 2160,
            pixelFormat: .nv12,
            scalePercent: 75
        )
        XCTAssertEqual(qhd75.outputWidth, 1920)
        XCTAssertEqual(qhd75.outputHeight, 1080)

        let qhd50 = try DisplaySelection.select(
            displays: qhd,
            requestedDisplayId: nil,
            requestedWidth: 3840,
            requestedHeight: 2160,
            pixelFormat: .nv12,
            scalePercent: 50
        )
        XCTAssertEqual(qhd50.outputWidth, 1280)
        XCTAssertEqual(qhd50.outputHeight, 720)

        // Retina 3024x1964 display at 50% inside 3840x2160 -> 1512x982.
        let retina = [
            DisplayDescriptor(displayId: 51, width: 3024, height: 1964, scaleFactor: 2.0, isPrimary: true),
        ]
        let retina50 = try DisplaySelection.select(
            displays: retina,
            requestedDisplayId: nil,
            requestedWidth: 3840,
            requestedHeight: 2160,
            pixelFormat: .nv12,
            scalePercent: 50
        )
        XCTAssertEqual(retina50.outputWidth, 1512)
        XCTAssertEqual(retina50.outputHeight, 982)

        // Ultrawide 5120x1440 with 0x0 native request and 50% scale -> 2560x720.
        let ultrawide = [
            DisplayDescriptor(displayId: 52, width: 5120, height: 1440, scaleFactor: 1.0, isPrimary: true),
        ]
        let uw50 = try DisplaySelection.select(
            displays: ultrawide,
            requestedDisplayId: nil,
            requestedWidth: 0,
            requestedHeight: 0,
            pixelFormat: .nv12,
            scalePercent: 50
        )
        XCTAssertEqual(uw50.outputWidth, 2560)
        XCTAssertEqual(uw50.outputHeight, 720)
    }

    func testFitHeightUltrawidePreservesVerticalSharpnessForUltrawideDisplays() throws {
        // 32:9 5120x1440 monitor with 1920x1200 client viewport:
        // Without fitHeightUltrawide -> crushed to 1920x540;
        // With fitHeightUltrawide -> 3840x1080 (capped at 3840w) for crisp Fit-Height panning.
        let superUltrawide = [
            DisplayDescriptor(displayId: 60, width: 5120, height: 1440, scaleFactor: 1.0, isPrimary: true),
        ]
        let crushed = try DisplaySelection.select(
            displays: superUltrawide,
            requestedDisplayId: nil,
            requestedWidth: 1920,
            requestedHeight: 1200,
            pixelFormat: .nv12,
            fitHeightUltrawide: false
        )
        XCTAssertEqual(crushed.outputWidth, 1920)
        XCTAssertEqual(crushed.outputHeight, 540)

        let crisp = try DisplaySelection.select(
            displays: superUltrawide,
            requestedDisplayId: nil,
            requestedWidth: 1920,
            requestedHeight: 1200,
            pixelFormat: .nv12,
            fitHeightUltrawide: true
        )
        XCTAssertEqual(crisp.outputWidth, 3840)
        XCTAssertEqual(crisp.outputHeight, 1080)

        // 21:9 3440x1440 monitor with 1920x1200 client viewport -> height-fitted 2866x1200.
        let ultrawide21x9 = [
            DisplayDescriptor(displayId: 61, width: 3440, height: 1440, scaleFactor: 1.0, isPrimary: true),
        ]
        let plan21x9 = try DisplaySelection.select(
            displays: ultrawide21x9,
            requestedDisplayId: nil,
            requestedWidth: 1920,
            requestedHeight: 1200,
            pixelFormat: .nv12,
            fitHeightUltrawide: true
        )
        XCTAssertEqual(plan21x9.outputWidth, 2866)
        XCTAssertEqual(plan21x9.outputHeight, 1200)

        // Standard 16:10 Retina display (3456x2234) is not ultrawide and keeps exact 1856x1200 fit.
        let retina16x10 = [
            DisplayDescriptor(displayId: 62, width: 3456, height: 2234, scaleFactor: 2.0, isPrimary: true),
        ]
        let retinaPlan = try DisplaySelection.select(
            displays: retina16x10,
            requestedDisplayId: nil,
            requestedWidth: 1920,
            requestedHeight: 1200,
            pixelFormat: .nv12,
            fitHeightUltrawide: true
        )
        XCTAssertEqual(retinaPlan.outputWidth, 1856)
        XCTAssertEqual(retinaPlan.outputHeight, 1200)
    }
}
