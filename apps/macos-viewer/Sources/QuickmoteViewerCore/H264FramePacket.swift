import Foundation

/// Compressed H.264 or HEVC Annex-B Access Unit packet received over `"QM2H"` pipe packets.
public struct H264FramePacket: Equatable, Sendable {
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let isKeyframe: Bool
    public let captureUs: UInt64
    public let encodeUs: UInt64
    public let annexBData: Data
    public let isHevc: Bool

    public init(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        isKeyframe: Bool,
        captureUs: UInt64,
        encodeUs: UInt64,
        annexBData: Data,
        isHevc: Bool = false
    ) {
        self.sequence = sequence
        self.width = width
        self.height = height
        self.isKeyframe = isKeyframe
        self.captureUs = captureUs
        self.encodeUs = encodeUs
        self.annexBData = annexBData
        self.isHevc = isHevc
    }
}
