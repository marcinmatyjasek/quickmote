import Foundation

/// Thread-safe single-slot mailbox that hands off the newest video frame from the
/// background pipe reader to the UI thread, coalescing stale unrendered frames when
/// the producer outpaces display refresh.
public final class LatestFrameMailbox: @unchecked Sendable {
    public struct StoreResult: Equatable, Sendable {
        /// `true` when the slot transitioned from empty -> occupied and the caller
        /// should schedule a UI drain on the main queue.
        public let needsSchedule: Bool
        /// Total number of overwritten (stale) frames dropped so far.
        public let coalescedCount: UInt64
    }

    private let lock = NSLock()
    private var pendingFrame: VideoFramePacket?
    private var coalescedFrames: UInt64 = 0

    public init() {}

    public var totalCoalescedFrames: UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return coalescedFrames
    }

    /// Replaces any unconsumed frame with `packet`.
    public func store(_ packet: VideoFramePacket) -> StoreResult {
        lock.lock()
        defer { lock.unlock() }

        let wasOccupied = (pendingFrame != nil)
        if wasOccupied {
            coalescedFrames &+= 1
        }
        pendingFrame = packet
        return StoreResult(needsSchedule: !wasOccupied, coalescedCount: coalescedFrames)
    }

    /// Consumes and returns the latest pending frame, or `nil` if none is waiting.
    public func takeLatest() -> VideoFramePacket? {
        lock.lock()
        defer { lock.unlock() }

        let frame = pendingFrame
        pendingFrame = nil
        return frame
    }
}
