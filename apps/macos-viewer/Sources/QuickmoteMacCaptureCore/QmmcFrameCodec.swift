import Foundation

/// Structured startup error codes emitted on `stderr` by `QuickmoteMacCapture`.
public enum QmmcErrorCode: String, Equatable, Sendable {
    case permissionDenied = "permission_denied"
    case sessionLocked = "session_locked"
    case noDisplay = "no_display"
    case backendUnavailable = "backend_unavailable"
    case invalidConfig = "invalid_config"
}

/// Errors encountered when encoding or decoding `QMMC` binary video packets.
public enum QmmcCodecError: Error, Equatable, CustomStringConvertible {
    case truncatedHeader(actual: Int)
    case invalidMagic
    case unknownPixelFormat(UInt8)
    case invalidDimensions(width: UInt32, height: UInt32, format: MacCapturePixelFormat)
    case payloadTooLarge(UInt32)
    case payloadLengthMismatch(expected: Int, actual: Int)
    case truncatedPayload(expected: Int, actual: Int)

    public var description: String {
        switch self {
        case .truncatedHeader(let actual):
            return "truncated QMMC header: expected \(QmmcFrameCodec.headerByteCount) bytes, got \(actual)"
        case .invalidMagic:
            return "invalid QMMC packet magic"
        case .unknownPixelFormat(let raw):
            return "unknown QMMC pixel format byte: \(raw)"
        case .invalidDimensions(let width, let height, let format):
            return "invalid QMMC dimensions \(width)x\(height) for \(format.rawValue)"
        case .payloadTooLarge(let size):
            return "QMMC payload length \(size) exceeds maximum \(QmmcFrameCodec.maxPayloadBytes)"
        case .payloadLengthMismatch(let expected, let actual):
            return "QMMC payload length mismatch: expected \(expected) bytes, got \(actual)"
        case .truncatedPayload(let expected, let actual):
            return "truncated QMMC payload: expected \(expected) bytes, got \(actual)"
        }
    }
}

/// A single raw video frame transported over the `QMMC` stdout wire protocol.
public struct QmmcFramePacket: Equatable, Sendable {
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let pixelFormat: MacCapturePixelFormat
    public let captureStartUs: UInt64
    public let captureDoneUs: UInt64
    public let payload: Data

    public init(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        pixelFormat: MacCapturePixelFormat,
        captureStartUs: UInt64,
        captureDoneUs: UInt64,
        payload: Data
    ) {
        self.sequence = sequence
        self.width = width
        self.height = height
        self.pixelFormat = pixelFormat
        self.captureStartUs = captureStartUs
        self.captureDoneUs = captureDoneUs
        self.payload = payload
    }
}

/// Encoder/decoder for the `QMMC` big-endian binary frame protocol and `stderr` control handshake.
public enum QmmcFrameCodec {
    /// Four-byte ASCII magic (`"QMMC"`).
    public static let magic: [UInt8] = [0x51, 0x4D, 0x4D, 0x43]

    /// Fixed big-endian header length in bytes.
    public static let headerByteCount: Int = 41

    /// Maximum permitted frame payload length (64 MiB).
    public static let maxPayloadBytes: UInt32 = 64 * 1024 * 1024

    /// Encodes a validated [`QmmcFramePacket`] into a 41-byte big-endian header + tight pixel payload.
    public static func encode(_ packet: QmmcFramePacket) throws -> Data {
        guard let expectedBytes = packet.pixelFormat.bytesPerFrame(width: packet.width, height: packet.height) else {
            throw QmmcCodecError.invalidDimensions(
                width: packet.width,
                height: packet.height,
                format: packet.pixelFormat
            )
        }
        guard packet.payload.count == expectedBytes else {
            throw QmmcCodecError.payloadLengthMismatch(expected: expectedBytes, actual: packet.payload.count)
        }
        guard expectedBytes <= Int(maxPayloadBytes) else {
            throw QmmcCodecError.payloadTooLarge(UInt32(clamping: expectedBytes))
        }

        var buffer = Data()
        buffer.reserveCapacity(headerByteCount + expectedBytes)
        buffer.append(contentsOf: magic)
        appendBigEndian(packet.sequence, to: &buffer)
        appendBigEndian(packet.width, to: &buffer)
        appendBigEndian(packet.height, to: &buffer)
        buffer.append(packet.pixelFormat.wireByte)
        appendBigEndian(packet.captureStartUs, to: &buffer)
        appendBigEndian(packet.captureDoneUs, to: &buffer)
        appendBigEndian(UInt32(expectedBytes), to: &buffer)
        buffer.append(packet.payload)
        return buffer
    }

    /// Decodes a single `QMMC` packet from the start of `bytes`.
    public static func decode(_ bytes: Data) throws -> (packet: QmmcFramePacket, consumed: Int) {
        guard bytes.count >= headerByteCount else {
            throw QmmcCodecError.truncatedHeader(actual: bytes.count)
        }

        let start = bytes.startIndex
        guard bytes[start] == magic[0],
              bytes[start + 1] == magic[1],
              bytes[start + 2] == magic[2],
              bytes[start + 3] == magic[3]
        else {
            throw QmmcCodecError.invalidMagic
        }

        let sequence = readBigEndianUInt64(bytes, offset: 4)
        let width = readBigEndianUInt32(bytes, offset: 12)
        let height = readBigEndianUInt32(bytes, offset: 16)
        let formatByte = bytes[start + 20]
        guard let pixelFormat = MacCapturePixelFormat(wireByte: formatByte) else {
            throw QmmcCodecError.unknownPixelFormat(formatByte)
        }
        let captureStartUs = readBigEndianUInt64(bytes, offset: 21)
        let captureDoneUs = readBigEndianUInt64(bytes, offset: 29)
        let payloadLen = readBigEndianUInt32(bytes, offset: 37)

        guard payloadLen <= maxPayloadBytes else {
            throw QmmcCodecError.payloadTooLarge(payloadLen)
        }
        guard let expectedBytes = pixelFormat.bytesPerFrame(width: width, height: height) else {
            throw QmmcCodecError.invalidDimensions(width: width, height: height, format: pixelFormat)
        }
        guard Int(payloadLen) == expectedBytes else {
            throw QmmcCodecError.payloadLengthMismatch(expected: expectedBytes, actual: Int(payloadLen))
        }

        let totalBytes = headerByteCount + expectedBytes
        guard bytes.count >= totalBytes else {
            throw QmmcCodecError.truncatedPayload(expected: expectedBytes, actual: bytes.count - headerByteCount)
        }

        let payload = Data(bytes[(start + headerByteCount)..<(start + totalBytes)])
        let packet = QmmcFramePacket(
            sequence: sequence,
            width: width,
            height: height,
            pixelFormat: pixelFormat,
            captureStartUs: captureStartUs,
            captureDoneUs: captureDoneUs,
            payload: payload
        )
        return (packet, totalBytes)
    }

    /// Formats the startup `READY` control line sent to `stderr`.
    public static func formatReadyLine(
        width: UInt32,
        height: UInt32,
        fps: UInt32,
        pixelFormat: MacCapturePixelFormat,
        displayId: UInt32,
        displays: Int,
        scale: Double
    ) -> String {
        "READY width=\(width) height=\(height) fps=\(fps) pixel_format=\(pixelFormat.rawValue) display_id=\(displayId) displays=\(displays) scale=\(scale)"
    }

    /// Formats a single-line startup `ERROR` control line sent to `stderr`.
    public static func formatErrorLine(code: QmmcErrorCode, detail: String) -> String {
        let sanitized = detail
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return "ERROR code=\(code.rawValue) detail=\(sanitized)"
    }

    private static func appendBigEndian(_ value: UInt32, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func appendBigEndian(_ value: UInt64, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func readBigEndianUInt32(_ data: Data, offset: Int) -> UInt32 {
        let idx = data.startIndex + offset
        return (UInt32(data[idx]) << 24)
            | (UInt32(data[idx + 1]) << 16)
            | (UInt32(data[idx + 2]) << 8)
            | UInt32(data[idx + 3])
    }

    private static func readBigEndianUInt64(_ data: Data, offset: Int) -> UInt64 {
        let high = UInt64(readBigEndianUInt32(data, offset: offset))
        let low = UInt64(readBigEndianUInt32(data, offset: offset + 4))
        return (high << 32) | low
    }
}
