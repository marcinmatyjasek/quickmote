import Dispatch
import Foundation

/// Summary latency and presentation pacing statistics for frame render commits.
public struct RenderLatencyStats: Codable, Equatable, Sendable {
    public let renderedFrameCount: UInt64
    public let sampleCount: Int
    public let minMs: Double
    public let p50Ms: Double
    public let p95Ms: Double
    public let maxMs: Double
    public let presentIntervalP95Ms: Double?
    public let presentIntervalP99Ms: Double?
    public let presentFps: Double?
    public let stutterCount100Ms: UInt64

    public init(
        renderedFrameCount: UInt64,
        sampleCount: Int,
        minMs: Double,
        p50Ms: Double,
        p95Ms: Double,
        maxMs: Double,
        presentIntervalP95Ms: Double? = nil,
        presentIntervalP99Ms: Double? = nil,
        presentFps: Double? = nil,
        stutterCount100Ms: UInt64 = 0
    ) {
        self.renderedFrameCount = renderedFrameCount
        self.sampleCount = sampleCount
        self.minMs = minMs
        self.p50Ms = p50Ms
        self.p95Ms = p95Ms
        self.maxMs = maxMs
        self.presentIntervalP95Ms = presentIntervalP95Ms
        self.presentIntervalP99Ms = presentIntervalP99Ms
        self.presentFps = presentFps
        self.stutterCount100Ms = stutterCount100Ms
    }
}

/// Tracks render commit durations in microseconds and on-screen presentation
/// inter-frame intervals over a bounded rolling window using O(1) ring buffers.
public struct RenderLatencyTracker: Sendable {
    private static let stutterThresholdNs: UInt64 = 100_000_000

    public let maxSamples: Int
    public private(set) var renderedFrameCount: UInt64 = 0
    public private(set) var stutterCount100Ms: UInt64 = 0
    private var buffer: [UInt64] = []
    private var writeIndex: Int = 0
    private var intervalBufferNs: [UInt64] = []
    private var intervalWriteIndex: Int = 0
    private var lastPresentedAtNs: UInt64?

    public init(maxSamples: Int = 1_000) {
        self.maxSamples = max(1, maxSamples)
        let reserveCount = min(self.maxSamples, 1_024)
        self.buffer.reserveCapacity(reserveCount)
        self.intervalBufferNs.reserveCapacity(reserveCount)
    }

    public mutating func record(
        durationUs: UInt64,
        presentedAtNs: UInt64 = DispatchTime.now().uptimeNanoseconds
    ) {
        renderedFrameCount &+= 1
        if buffer.count < maxSamples {
            buffer.append(durationUs)
        } else {
            buffer[writeIndex] = durationUs
        }
        writeIndex += 1
        if writeIndex >= maxSamples {
            writeIndex = 0
        }

        if let previousNs = lastPresentedAtNs {
            let intervalNs = presentedAtNs >= previousNs ? (presentedAtNs - previousNs) : 0
            if intervalNs > Self.stutterThresholdNs {
                stutterCount100Ms &+= 1
            }
            if intervalBufferNs.count < maxSamples {
                intervalBufferNs.append(intervalNs)
            } else {
                intervalBufferNs[intervalWriteIndex] = intervalNs
            }
            intervalWriteIndex += 1
            if intervalWriteIndex >= maxSamples {
                intervalWriteIndex = 0
            }
            if presentedAtNs > previousNs {
                lastPresentedAtNs = presentedAtNs
            }
        } else {
            lastPresentedAtNs = presentedAtNs
        }
    }

    public func stats() -> RenderLatencyStats? {
        guard !buffer.isEmpty else {
            return nil
        }

        let sorted = buffer.sorted()
        let count = sorted.count

        let minUs = sorted[0]
        let maxUs = sorted[count - 1]
        let p50Us = percentileNearestRank(sorted, percentile: 0.50)
        let p95Us = percentileNearestRank(sorted, percentile: 0.95)

        let presentP95Ms: Double?
        let presentP99Ms: Double?
        let presentFps: Double?
        if !intervalBufferNs.isEmpty {
            let sortedIntervals = intervalBufferNs.sorted()
            let p95Ns = percentileNearestRank(sortedIntervals, percentile: 0.95)
            let p99Ns = percentileNearestRank(sortedIntervals, percentile: 0.99)
            presentP95Ms = Double(p95Ns) / 1_000_000.0
            presentP99Ms = Double(p99Ns) / 1_000_000.0
            let totalNs = intervalBufferNs.reduce(0.0) { $0 + Double($1) }
            presentFps = totalNs > 0.0
                ? (Double(intervalBufferNs.count) * 1_000_000_000.0) / totalNs
                : nil
        } else {
            presentP95Ms = nil
            presentP99Ms = nil
            presentFps = nil
        }

        return RenderLatencyStats(
            renderedFrameCount: renderedFrameCount,
            sampleCount: count,
            minMs: Double(minUs) / 1_000.0,
            p50Ms: Double(p50Us) / 1_000.0,
            p95Ms: Double(p95Us) / 1_000.0,
            maxMs: Double(maxUs) / 1_000.0,
            presentIntervalP95Ms: presentP95Ms,
            presentIntervalP99Ms: presentP99Ms,
            presentFps: presentFps,
            stutterCount100Ms: stutterCount100Ms
        )
    }

    private func percentileNearestRank(_ sorted: [UInt64], percentile: Double) -> UInt64 {
        let count = sorted.count
        let rank = Int(ceil(percentile * Double(count)))
        let index = min(count - 1, max(0, rank - 1))
        return sorted[index]
    }
}
