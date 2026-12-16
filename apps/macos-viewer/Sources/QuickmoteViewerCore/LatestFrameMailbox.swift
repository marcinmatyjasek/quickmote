import CoreGraphics
import Foundation

/// A ready-to-present frame handed off from the background reader to the UI thread,
/// avoiding redundant BGRA copies when `QM2H` frames are decoded in-process via VideoToolbox.
public enum RenderedFrameEntry: Sendable {
    case rawFrame(VideoFramePacket)
    case decodedImage(DecodedVideoImage)
    case decodedSurface(DecodedVideoSurface)

    public var sequence: UInt64 {
        switch self {
        case .rawFrame(let packet):
            return packet.sequence
        case .decodedImage(let decoded):
            return decoded.sequence
        case .decodedSurface(let decoded):
            return decoded.sequence
        }
    }

    public var width: UInt32 {
        switch self {
        case .rawFrame(let packet):
            return packet.width
        case .decodedImage(let decoded):
            return decoded.width
        case .decodedSurface(let decoded):
            return decoded.width
        }
    }

    public var height: UInt32 {
        switch self {
        case .rawFrame(let packet):
            return packet.height
        case .decodedImage(let decoded):
            return decoded.height
        case .decodedSurface(let decoded):
            return decoded.height
        }
    }

    /// Returns a `CALayer.contents`-compatible object (`IOSurface` for zero-copy
    /// VideoToolbox surfaces, or `CGImage` for pre-decoded/raw frames).
    public func resolveLayerContents() -> Any? {
        switch self {
        case .rawFrame(let packet):
            return packet.makeCGImage()
        case .decodedImage(let decoded):
            return decoded.image
        case .decodedSurface(let decoded):
            return decoded.ioSurfaceObject ?? decoded.makeCGImage()
        }
    }

    /// Returns a `CGImage` ready for `CALayer.contents` assignment without copying
    /// already-decoded `VideoToolbox` images.
    public func resolveCGImage() -> CGImage? {
        switch self {
        case .rawFrame(let packet):
            return packet.makeCGImage()
        case .decodedImage(let decoded):
            return decoded.image
        case .decodedSurface(let decoded):
            return decoded.makeCGImage()
        }
    }
}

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
    private var pendingEntry: RenderedFrameEntry?
    private var coalescedFrames: UInt64 = 0

    public init() {}

    public var totalCoalescedFrames: UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return coalescedFrames
    }

    /// Replaces any unconsumed frame entry with `entry`.
    public func store(_ entry: RenderedFrameEntry) -> StoreResult {
        lock.lock()
        defer { lock.unlock() }

        let wasOccupied = (pendingEntry != nil)
        if wasOccupied {
            coalescedFrames &+= 1
        }
        pendingEntry = entry
        return StoreResult(needsSchedule: !wasOccupied, coalescedCount: coalescedFrames)
    }

    /// Replaces any unconsumed frame with raw BGRA `packet`.
    public func store(_ packet: VideoFramePacket) -> StoreResult {
        store(.rawFrame(packet))
    }

    /// Replaces any unconsumed frame with an already-decoded `DecodedVideoImage`.
    public func store(_ decoded: DecodedVideoImage) -> StoreResult {
        store(.decodedImage(decoded))
    }

    /// Replaces any unconsumed frame with a zero-copy `DecodedVideoSurface`.
    public func store(_ decoded: DecodedVideoSurface) -> StoreResult {
        store(.decodedSurface(decoded))
    }

    /// Consumes and returns the latest pending frame entry, or `nil` if none is waiting.
    public func takeLatest() -> RenderedFrameEntry? {
        lock.lock()
        defer { lock.unlock() }

        let entry = pendingEntry
        pendingEntry = nil
        return entry
    }
}
