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
}
