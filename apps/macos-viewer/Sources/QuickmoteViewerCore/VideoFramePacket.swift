import CoreGraphics
import Foundation

/// Decoded BGRA8888 video frame packet received over `"QM2F"` pipe packets.
public struct VideoFramePacket: Equatable, Sendable {
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let captureToDecodeUs: UInt64
    public let bgraData: Data

    public init(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        captureToDecodeUs: UInt64,
        bgraData: Data
    ) {
        self.sequence = sequence
        self.width = width
        self.height = height
        self.captureToDecodeUs = captureToDecodeUs
        self.bgraData = bgraData
    }

    /// Converts tightly packed BGRA8888 pixel bytes into a `CGImage` suitable for
    /// zero-copy assignment to `CALayer.contents`.
    public func makeCGImage() -> CGImage? {
        guard width > 0, height > 0 else {
            return nil
        }

        let widthInt = Int(width)
        let heightInt = Int(height)
        let (bytesPerRow, rowOverflow) = widthInt.multipliedReportingOverflow(by: 4)
        guard !rowOverflow else {
            return nil
        }
        let (expectedBytes, totalOverflow) = bytesPerRow.multipliedReportingOverflow(by: heightInt)
        guard !totalOverflow, bgraData.count == expectedBytes else {
            return nil
        }

        guard let provider = CGDataProvider(data: bgraData as CFData) else {
            return nil
        }

        let colorSpace = CGColorSpaceCreateDeviceRGB()
        // Little-endian 32-bit xRGB maps memory bytes [B, G, R, A/x] to RGB while
        // ignoring alpha so desktop frames with alpha=0 render opaquely.
        let bitmapInfo = CGBitmapInfo(
            rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        )

        return CGImage(
            width: widthInt,
            height: heightInt,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: bytesPerRow,
            space: colorSpace,
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        )
    }
}
