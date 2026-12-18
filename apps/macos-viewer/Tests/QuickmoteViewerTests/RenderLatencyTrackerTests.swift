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

    func testRingBufferWraparoundComputesExactPercentilesAfterExceedingMaxSamples() throws {
        var tracker = RenderLatencyTracker(maxSamples: 20)

        // Fill more than 3 full rotations with large outliers so writeIndex wraps multiple times.
        for i in 0..<65 {
            tracker.record(durationUs: UInt64(50_000 + i * 100))
        }

        // Write 20 final samples (100..2000 us in scrambled order) overwriting the full ring.
        let finalWindow: [UInt64] = [
            1500, 100, 1900, 400, 2000,
            700, 200, 1100, 800, 500,
            1600, 300, 1200, 900, 600,
            1700, 1300, 1800, 1000, 1400,
        ]
        for us in finalWindow {
            tracker.record(durationUs: us)
        }

        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(stats.renderedFrameCount, 85)
        XCTAssertEqual(stats.sampleCount, 20)
        XCTAssertEqual(stats.minMs, 0.1, accuracy: 0.0001)
        XCTAssertEqual(stats.p50Ms, 1.0, accuracy: 0.0001)
        XCTAssertEqual(stats.p95Ms, 1.9, accuracy: 0.0001)
        XCTAssertEqual(stats.maxMs, 2.0, accuracy: 0.0001)

        // Verify partial wraparound replaces only the oldest entry (1500 us) with 50 us.
        tracker.record(durationUs: 50)
        let afterOneMore = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(afterOneMore.renderedFrameCount, 86)
        XCTAssertEqual(afterOneMore.sampleCount, 20)
        XCTAssertEqual(afterOneMore.minMs, 0.05, accuracy: 0.0001)
        // Sorted window is now: 50, 100, 200, ..., 1000 (idx 10), ..., 1400, 1600, 1700, 1800, 1900 (idx 18), 2000
        // p50 rank = ceil(0.50 * 20) = 10 -> index 9 -> 900 us = 0.9 ms
        // p95 rank = ceil(0.95 * 20) = 19 -> index 18 -> 1900 us = 1.9 ms
        XCTAssertEqual(afterOneMore.p50Ms, 0.9, accuracy: 0.0001)
        XCTAssertEqual(afterOneMore.p95Ms, 1.9, accuracy: 0.0001)
        XCTAssertEqual(afterOneMore.maxMs, 2.0, accuracy: 0.0001)

        // Edge case: maxSamples == 1 always retains only the latest sample.
        var singleSlot = RenderLatencyTracker(maxSamples: 1)
        singleSlot.record(durationUs: 9_999)
        singleSlot.record(durationUs: 420)
        let singleStats = try XCTUnwrap(singleSlot.stats())
        XCTAssertEqual(singleStats.renderedFrameCount, 2)
        XCTAssertEqual(singleStats.sampleCount, 1)
        XCTAssertEqual(singleStats.minMs, 0.42, accuracy: 0.0001)
        XCTAssertEqual(singleStats.p50Ms, 0.42, accuracy: 0.0001)
        XCTAssertEqual(singleStats.p95Ms, 0.42, accuracy: 0.0001)
        XCTAssertEqual(singleStats.maxMs, 0.42, accuracy: 0.0001)
    }

    func testTracksPresentationInterFrameIntervalsFpsAndStuttersOver100Ms() throws {
        var tracker = RenderLatencyTracker(maxSamples: 100)

        // First frame has no inter-frame interval yet.
        var tsNs: UInt64 = 1_000_000_000
        tracker.record(durationUs: 500, presentedAtNs: tsNs)
        let firstStats = try XCTUnwrap(tracker.stats())
        XCTAssertNil(firstStats.presentIntervalP95Ms)
        XCTAssertNil(firstStats.presentIntervalP99Ms)
        XCTAssertNil(firstStats.presentFps)
        XCTAssertEqual(firstStats.stutterCount100Ms, 0)

        // Record 95 steady 16 ms intervals, 3 at 20 ms, 1 at 100 ms (exact boundary: not a stutter),
        // and 1 stutter at 125 ms (> 100 ms). Total: 100 intervals.
        for _ in 0..<95 {
            tsNs += 16_000_000
            tracker.record(durationUs: 500, presentedAtNs: tsNs)
        }
        for _ in 0..<3 {
            tsNs += 20_000_000
            tracker.record(durationUs: 500, presentedAtNs: tsNs)
        }
        tsNs += 100_000_000
        tracker.record(durationUs: 500, presentedAtNs: tsNs)

        tsNs += 125_000_000
        tracker.record(durationUs: 500, presentedAtNs: tsNs)

        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(stats.renderedFrameCount, 101)
        XCTAssertEqual(stats.stutterCount100Ms, 1)
        // Sorted 100 intervals: 95x 16ms (indices 0..94), 3x 20ms (95..97), 1x 100ms (98), 1x 125ms (99)
        // p95 -> index 94 -> 16.0 ms; p99 -> index 98 -> 100.0 ms
        XCTAssertEqual(try XCTUnwrap(stats.presentIntervalP95Ms), 16.0, accuracy: 0.001)
        XCTAssertEqual(try XCTUnwrap(stats.presentIntervalP99Ms), 100.0, accuracy: 0.001)
        // Total duration = 95*16 + 3*20 + 100 + 125 = 1805 ms -> 100 / 1.805 = 55.40166 FPS
        XCTAssertEqual(try XCTUnwrap(stats.presentFps), 100.0 / 1.805, accuracy: 0.01)

        // Add a second stutter (150 ms) and confirm cumulative stutter counter increments.
        tsNs += 150_000_000
        tracker.record(durationUs: 500, presentedAtNs: tsNs)
        let afterSecondStutter = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(afterSecondStutter.stutterCount100Ms, 2)
    }

    func testSteady60FpsPresentationCadenceReportsAccuratePresentFps() throws {
        var tracker = RenderLatencyTracker(maxSamples: 60)
        var tsNs: UInt64 = 10_000_000_000
        tracker.record(durationUs: 300, presentedAtNs: tsNs)
        for _ in 0..<60 {
            tsNs += 16_666_667
            tracker.record(durationUs: 300, presentedAtNs: tsNs)
        }
        let stats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(try XCTUnwrap(stats.presentFps), 60.0, accuracy: 0.05)
        XCTAssertEqual(try XCTUnwrap(stats.presentIntervalP95Ms), 16.6667, accuracy: 0.01)
        XCTAssertEqual(try XCTUnwrap(stats.presentIntervalP99Ms), 16.6667, accuracy: 0.01)
        XCTAssertEqual(stats.stutterCount100Ms, 0)
    }

    func testPresentFpsUsesTwoSecondRollingWindowNotSessionAverage() throws {
        var tracker = RenderLatencyTracker(maxSamples: 1_000)
        var tsNs: UInt64 = 1_000_000_000
        tracker.record(durationUs: 400, presentedAtNs: tsNs)

        // Slow phase: 5 FPS (200 ms intervals) for 3 seconds (15 intervals, all > 100 ms stutters).
        for _ in 0..<15 {
            tsNs += 200_000_000
            tracker.record(durationUs: 400, presentedAtNs: tsNs)
        }
        let slowStats = try XCTUnwrap(tracker.stats())
        XCTAssertEqual(try XCTUnwrap(slowStats.presentFps), 5.0, accuracy: 0.1)
        XCTAssertEqual(slowStats.stutterCount100Ms, 15)

        // Smooth phase: 60 FPS (16.666667 ms intervals) for 2 seconds (120 intervals).
        // Old 5 FPS timestamps fall outside the 2-second sliding window and must be evicted.
        for _ in 0..<120 {
            tsNs += 16_666_667
            tracker.record(durationUs: 400, presentedAtNs: tsNs)
        }

        let recoveredStats = try XCTUnwrap(tracker.stats())
        // Session average across all 135 intervals over 5 seconds would be ~27 FPS;
        // the 2-second rolling window must reflect ~60 FPS.
        XCTAssertEqual(try XCTUnwrap(recoveredStats.presentFps), 60.0, accuracy: 0.5)
        // Cumulative stutter count and interval percentiles remain intact.
        XCTAssertEqual(recoveredStats.stutterCount100Ms, 15)
        XCTAssertNotNil(recoveredStats.presentIntervalP95Ms)
        XCTAssertNotNil(recoveredStats.presentIntervalP99Ms)
    }
}
