import XCTest
@testable import QuickmoteViewerCore

final class TouchpadContactTrackerTests: XCTestCase {
    func testSingleFingerAndZeroTouchesEmitNothingWhenIdle() {
        var tracker = TouchpadContactTracker()
        XCTAssertFalse(tracker.isMultitouchActive)

        XCTAssertNil(tracker.update(touching: []))
        XCTAssertFalse(tracker.isMultitouchActive)

        XCTAssertNil(tracker.update(touching: [RawTrackpadTouch(id: 1, normalizedX: 0.5, normalizedY: 0.5)]))
        XCTAssertFalse(tracker.isMultitouchActive)

        XCTAssertNil(tracker.cancel())
        XCTAssertFalse(tracker.isMultitouchActive)
    }

    func testCoordinateConversionFlipsYAndClampsOutOfRangeValues() {
        var tracker = TouchpadContactTracker()

        // Bottom-left (0, 0) on macOS -> top-left (0, 65535) on Linux
        // Top-right (1, 1) on macOS -> top-left (65535, 0) on Linux
        let corners = tracker.update(touching: [
            RawTrackpadTouch(id: 10, normalizedX: 0.0, normalizedY: 0.0),
            RawTrackpadTouch(id: 20, normalizedX: 1.0, normalizedY: 1.0),
        ])
        XCTAssertTrue(tracker.isMultitouchActive)
        XCTAssertEqual(corners, [
            TouchpadContact(slot: 0, xNorm: 0, yNorm: 65_535),
            TouchpadContact(slot: 1, xNorm: 65_535, yNorm: 0),
        ])

        // Midpoint and out-of-range clamping
        let clamped = tracker.update(touching: [
            RawTrackpadTouch(id: 10, normalizedX: -0.25, normalizedY: 1.5),
            RawTrackpadTouch(id: 20, normalizedX: 1.75, normalizedY: -0.5),
            RawTrackpadTouch(id: 30, normalizedX: 0.5, normalizedY: 0.5),
        ])
        XCTAssertEqual(clamped, [
            TouchpadContact(slot: 0, xNorm: 0, yNorm: 0),
            TouchpadContact(slot: 1, xNorm: 65_535, yNorm: 65_535),
            TouchpadContact(slot: 2, xNorm: 32_768, yNorm: 32_768),
        ])
    }

    func testMaintainsStableSlotsReusesLowestFreeSlotAndSortsBySlot() {
        var tracker = TouchpadContactTracker()

        // Start with 3 fingers -> slots 0, 1, 2
        let frame1 = tracker.update(touching: [
            RawTrackpadTouch(id: 100, normalizedX: 0.2, normalizedY: 0.8),
            RawTrackpadTouch(id: 200, normalizedX: 0.5, normalizedY: 0.5),
            RawTrackpadTouch(id: 300, normalizedX: 0.8, normalizedY: 0.2),
        ])
        XCTAssertEqual(frame1?.map(\.slot), [0, 1, 2])

        // Middle finger (id 200, slot 1) lifts; remaining fingers delivered in reversed input order
        let frame2 = tracker.update(touching: [
            RawTrackpadTouch(id: 300, normalizedX: 0.85, normalizedY: 0.25),
            RawTrackpadTouch(id: 100, normalizedX: 0.25, normalizedY: 0.75),
        ])
        XCTAssertEqual(frame2?.map(\.slot), [0, 2])
        XCTAssertEqual(frame2?[0].xNorm, UInt16((0.25 * 65_535.0).rounded()))
        XCTAssertEqual(frame2?[1].xNorm, UInt16((0.85 * 65_535.0).rounded()))

        // New finger (id 400) touches -> must reuse lowest free slot (1) and output sorted [0, 1, 2]
        let frame3 = tracker.update(touching: [
            RawTrackpadTouch(id: 300, normalizedX: 0.9, normalizedY: 0.1),
            RawTrackpadTouch(id: 400, normalizedX: 0.4, normalizedY: 0.6),
            RawTrackpadTouch(id: 100, normalizedX: 0.1, normalizedY: 0.9),
        ])
        XCTAssertEqual(frame3?.map(\.slot), [0, 1, 2])
        XCTAssertEqual(frame3?[0].xNorm, UInt16((0.1 * 65_535.0).rounded()))
        XCTAssertEqual(frame3?[1].xNorm, UInt16((0.4 * 65_535.0).rounded()))
        XCTAssertEqual(frame3?[2].xNorm, UInt16((0.9 * 65_535.0).rounded()))
    }

    func testCapsContactsAtFiveAndPreservesExistingActiveSlots() {
        var tracker = TouchpadContactTracker()

        // 6 fingers land simultaneously -> capped at 5 (slots 0..4)
        let sixNew = (1...6).map { idx in
            RawTrackpadTouch(id: idx, normalizedX: Double(idx) / 10.0, normalizedY: 0.5)
        }
        let frame1 = tracker.update(touching: sixNew)
        XCTAssertEqual(frame1?.count, 5)
        XCTAssertEqual(frame1?.map(\.slot), [0, 1, 2, 3, 4])

        // Even if the 6th finger appears first in the next array, existing 5 slots stay intact
        let reorderedWithSixthFirst = [
            RawTrackpadTouch(id: 99, normalizedX: 0.99, normalizedY: 0.99),
            RawTrackpadTouch(id: 5, normalizedX: 0.5, normalizedY: 0.5),
            RawTrackpadTouch(id: 4, normalizedX: 0.4, normalizedY: 0.5),
            RawTrackpadTouch(id: 3, normalizedX: 0.3, normalizedY: 0.5),
            RawTrackpadTouch(id: 2, normalizedX: 0.2, normalizedY: 0.5),
            RawTrackpadTouch(id: 1, normalizedX: 0.1, normalizedY: 0.5),
        ]
        let frame2 = tracker.update(touching: reorderedWithSixthFirst)
        XCTAssertEqual(frame2?.count, 5)
        XCTAssertEqual(frame2?.map(\.slot), [0, 1, 2, 3, 4])
        XCTAssertEqual(frame2?[0].xNorm, UInt16((0.1 * 65_535.0).rounded()))
        XCTAssertEqual(frame2?[4].xNorm, UInt16((0.5 * 65_535.0).rounded()))
    }

    func testLiftFromTwoToOneEmitsExplicitEmptyLiftFrameOnceThenReturnsNil() {
        var tracker = TouchpadContactTracker()

        let active = tracker.update(touching: [
            RawTrackpadTouch(id: 1, normalizedX: 0.3, normalizedY: 0.7),
            RawTrackpadTouch(id: 2, normalizedX: 0.6, normalizedY: 0.7),
        ])
        XCTAssertEqual(active?.count, 2)
        XCTAssertTrue(tracker.isMultitouchActive)

        // Transition 2 -> 1 finger: must emit explicit empty lift frame `[]`
        let lift = tracker.update(touching: [
            RawTrackpadTouch(id: 1, normalizedX: 0.31, normalizedY: 0.7),
        ])
        XCTAssertEqual(lift, [])
        XCTAssertFalse(tracker.isMultitouchActive)

        // Subsequent 1-finger moves return nil (back on absolute pointer)
        XCTAssertNil(tracker.update(touching: [
            RawTrackpadTouch(id: 1, normalizedX: 0.35, normalizedY: 0.7),
        ]))
        XCTAssertNil(tracker.update(touching: []))

        // Next 2-finger gesture starts fresh from slot 0
        let nextGesture = tracker.update(touching: [
            RawTrackpadTouch(id: 50, normalizedX: 0.4, normalizedY: 0.4),
            RawTrackpadTouch(id: 60, normalizedX: 0.6, normalizedY: 0.4),
        ])
        XCTAssertEqual(nextGesture?.map(\.slot), [0, 1])
        XCTAssertTrue(tracker.isMultitouchActive)

        // Transition 2 -> 0 fingers directly also emits `[]`
        XCTAssertEqual(tracker.update(touching: []), [])
        XCTAssertFalse(tracker.isMultitouchActive)
        XCTAssertNil(tracker.update(touching: []))
    }

    func testCancelEmitsLiftFrameOnlyWhenMultitouchWasActive() {
        var tracker = TouchpadContactTracker()

        XCTAssertNil(tracker.cancel())

        _ = tracker.update(touching: [
            RawTrackpadTouch(id: 7, normalizedX: 0.2, normalizedY: 0.2),
            RawTrackpadTouch(id: 8, normalizedX: 0.8, normalizedY: 0.8),
        ])
        XCTAssertTrue(tracker.isMultitouchActive)

        XCTAssertEqual(tracker.cancel(), [])
        XCTAssertFalse(tracker.isMultitouchActive)
        XCTAssertNil(tracker.cancel())
    }

    func testDuplicateIdsInSameSampleAreDeduplicatedBeforeCounting() {
        var tracker = TouchpadContactTracker()

        // Same finger ID repeated twice should count as 1 finger, not 2
        XCTAssertNil(tracker.update(touching: [
            RawTrackpadTouch(id: 42, normalizedX: 0.5, normalizedY: 0.5),
            RawTrackpadTouch(id: 42, normalizedX: 0.5, normalizedY: 0.5),
        ]))
        XCTAssertFalse(tracker.isMultitouchActive)
    }
}
