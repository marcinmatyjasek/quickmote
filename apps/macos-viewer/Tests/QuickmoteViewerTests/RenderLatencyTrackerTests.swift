import XCTest
@testable import QuickmoteViewerCore

final class RenderLatencyTrackerTests: XCTestCase {
    func testReturnsNilStatsBeforeAnySamplesRecorded() {
        let tracker = RenderLatencyTracker()
        XCTAssertEqual(tracker.renderedFrameCount, 0)
        XCTAssertNil(tracker.stats())
    }

    func testComputesExactMinP50P95MaxAndFrameCount() throws {
        var tracker = RenderLatencyTracker()

        // Record 20 durations from 100 us (0.1 ms) to 2000 us (2.0 ms) in scrambled order.
        let samplesUs: [UInt64] = [
            1500, 100, 1900, 400, 2000,
            700, 200, 1100, 800, 500,
            1600, 300, 1200, 900, 600,
            1700, 1300, 1800, 1000, 1400,
        ]
        for us in samplesUs {
            tracker.record(durationUs: us)
        }

        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(stats.renderedFrameCount, 20)
        XCTAssertEqual(stats.sampleCount, 20)
        XCTAssertEqual(stats.minMs, 0.1, accuracy: 0.0001)
        XCTAssertEqual(stats.p50Ms, 1.0, accuracy: 0.0001)
        XCTAssertEqual(stats.p95Ms, 1.9, accuracy: 0.0001)
        XCTAssertEqual(stats.maxMs, 2.0, accuracy: 0.0001)
    }

    func testSingleSampleProducesIdenticalMinP50P95Max() throws {
        var tracker = RenderLatencyTracker()
        tracker.record(durationUs: 650)

        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(stats.renderedFrameCount, 1)
        XCTAssertEqual(stats.sampleCount, 1)
        XCTAssertEqual(stats.minMs, 0.65, accuracy: 0.0001)
        XCTAssertEqual(stats.p50Ms, 0.65, accuracy: 0.0001)
        XCTAssertEqual(stats.p95Ms, 0.65, accuracy: 0.0001)
        XCTAssertEqual(stats.maxMs, 0.65, accuracy: 0.0001)
    }

    func testBoundedRollingWindowRetainsTotalRenderedCount() throws {
        var tracker = RenderLatencyTracker(maxSamples: 5)
        // Old outliers (10_000 us) should roll off once 5 newer samples arrive.
        tracker.record(durationUs: 10_000)
        tracker.record(durationUs: 10_000)

        for us: UInt64 in [200, 400, 600, 800, 1000] {
            tracker.record(durationUs: us)
        }

        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(stats.renderedFrameCount, 7)
        XCTAssertEqual(stats.sampleCount, 5)
        XCTAssertEqual(stats.minMs, 0.2, accuracy: 0.0001)
        XCTAssertEqual(stats.p50Ms, 0.6, accuracy: 0.0001)
        XCTAssertEqual(stats.maxMs, 1.0, accuracy: 0.0001)
    }
}
