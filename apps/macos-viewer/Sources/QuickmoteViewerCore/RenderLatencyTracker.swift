import Foundation

/// Summary latency statistics for frame render commits.
public struct RenderLatencyStats: Codable, Equatable, Sendable {
    public let renderedFrameCount: UInt64
    public let sampleCount: Int
    public let minMs: Double
    public let p50Ms: Double
    public let p95Ms: Double
    public let maxMs: Double

    public init(
        renderedFrameCount: UInt64,
        sampleCount: Int,
        minMs: Double,
        p50Ms: Double,
        p95Ms: Double,
        maxMs: Double
    ) {
        self.renderedFrameCount = renderedFrameCount
        self.sampleCount = sampleCount
        self.minMs = minMs
        self.p50Ms = p50Ms
        self.p95Ms = p95Ms
        self.maxMs = maxMs
    }
}

/// Tracks render commit durations in microseconds over a bounded rolling window
/// using an O(1) circular ring buffer.
public struct RenderLatencyTracker: Sendable {
    public let maxSamples: Int
    public private(set) var renderedFrameCount: UInt64 = 0
    private var buffer: [UInt64] = []
    private var writeIndex: Int = 0

    public init(maxSamples: Int = 1_000) {
        self.maxSamples = max(1, maxSamples)
        self.buffer.reserveCapacity(min(self.maxSamples, 1_024))
    }

    public mutating func record(durationUs: UInt64) {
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

        return RenderLatencyStats(
            renderedFrameCount: renderedFrameCount,
            sampleCount: count,
            minMs: Double(minUs) / 1_000.0,
            p50Ms: Double(p50Us) / 1_000.0,
            p95Ms: Double(p95Us) / 1_000.0,
            maxMs: Double(maxUs) / 1_000.0
        )
    }

    private func percentileNearestRank(_ sorted: [UInt64], percentile: Double) -> UInt64 {
        let count = sorted.count
        let rank = Int(ceil(percentile * Double(count)))
        let index = min(count - 1, max(0, rank - 1))
        return sorted[index]
    }
}
