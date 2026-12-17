import Foundation

/// Deterministic offline self-test suite invoked by `QuickmoteMacCapture --self-test`.
public enum MacCaptureSelfTest {
    public enum SelfTestError: Error, CustomStringConvertible {
        case assertionFailed(String)

        public var description: String {
            switch self {
            case .assertionFailed(let message):
                return "self-test assertion failed: \(message)"
            }
        }
    }

    /// Runs offline checks covering CLI parsing, display selection, BGRA8/NV12 stride packing,
    /// and `QMMC` wire-protocol round-tripping.
    public static func run() throws {
        // 1. CLI parsing
        let parsed = try MacCaptureCliOptions.parse([
            "--width", "1280",
            "--height", "720",
            "--fps", "60",
            "--pixel-format", "nv12",
            "--frames", "3",
        ])
        guard parsed.width == 1280, parsed.height == 720, parsed.fps == 60,
              parsed.pixelFormat == .nv12, parsed.frames == 3
        else {
            throw SelfTestError.assertionFailed("CLI parsing mismatch")
        }

        // 2. Display selection + NV12 even clamping
        let displays = [
            DisplayDescriptor(displayId: 1, width: 1920, height: 1080, scaleFactor: 1.0, isPrimary: false),
            DisplayDescriptor(displayId: 2, width: 1511, height: 983, scaleFactor: 2.0, isPrimary: true),
        ]
        let plan = try DisplaySelection.select(
            displays: displays,
            requestedDisplayId: nil,
            requestedWidth: 0,
            requestedHeight: 0,
            pixelFormat: .nv12
        )
        guard plan.display.displayId == 2, plan.outputWidth == 1510, plan.outputHeight == 982 else {
            throw SelfTestError.assertionFailed("DisplaySelection clamping mismatch")
        }

        // 3. Strided BGRA8 packing
        let bgraStrided = Data([
            1, 2, 3, 255, 4, 5, 6, 255, 0xAA, 0xBB, 0xCC, 0xDD,
            7, 8, 9, 255, 10, 11, 12, 255, 0xAA, 0xBB, 0xCC, 0xDD,
        ])
        let bgraPacked = try PixelBufferPacker.packBgra8(
            source: bgraStrided,
            width: 2,
            height: 2,
            bytesPerRow: 12
        )
        guard bgraPacked.count == 16, bgraPacked[0] == 1, bgraPacked[8] == 7 else {
            throw SelfTestError.assertionFailed("BGRA8 stride packing mismatch")
        }

        // 4. Strided NV12 packing
        let yStrided = Data([
            16, 17, 0xEE, 0xEE,
            18, 19, 0xEE, 0xEE,
        ])
        let uvStrided = Data([
            128, 129, 0xFF, 0xFF,
        ])
        let nv12Packed = try PixelBufferPacker.packNv12(
            yPlane: yStrided,
            yBytesPerRow: 4,
            uvPlane: uvStrided,
            uvBytesPerRow: 4,
            width: 2,
            height: 2
        )
        guard nv12Packed == Data([16, 17, 18, 19, 128, 129]) else {
            throw SelfTestError.assertionFailed("NV12 stride packing mismatch")
        }

        // 5. QMMC encode/decode round-trip
        let packet = QmmcFramePacket(
            sequence: 7,
            width: 2,
            height: 2,
            pixelFormat: .nv12,
            captureStartUs: 5_000,
            captureDoneUs: 6_500,
            payload: nv12Packed
        )
        let encoded = try QmmcFrameCodec.encode(packet)
        let decoded = try QmmcFrameCodec.decode(encoded)
        guard decoded.consumed == encoded.count, decoded.packet == packet else {
            throw SelfTestError.assertionFailed("QMMC round-trip mismatch")
        }
    }
}
