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

    /// Formats the startup `READY_ENCODED` control line sent to `stderr` in `--encode` mode.
    public static func formatReadyEncodedLine(
        width: UInt32,
        height: UInt32,
        fps: UInt32,
        codec: String,
        displayId: UInt32,
        displays: Int,
        scale: Double,
        hardwareAccelerated: Bool
    ) -> String {
        QmehFrameCodec.formatReadyEncodedLine(
            width: width,
            height: height,
            fps: fps,
            codec: codec,
            displayId: displayId,
            displays: displays,
            scale: scale,
            hardwareAccelerated: hardwareAccelerated
        )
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

/// Errors encountered when encoding, decoding, or converting `QMEH` encoded video packets.
public enum QmehCodecError: Error, Equatable, CustomStringConvertible {
    case truncatedHeader(actual: Int)
    case invalidMagic
    case emptyPayload
    case payloadTooLarge(UInt32)
    case truncatedPayload(expected: Int, actual: Int)
    case truncatedNalLengthPrefix(offset: Int, remaining: Int)
    case zeroLengthNalUnit(offset: Int)
    case truncatedNalUnit(offset: Int, declared: Int, remaining: Int)

    public var description: String {
        switch self {
        case .truncatedHeader(let actual):
            return "truncated QMEH header: expected \(QmehFrameCodec.headerByteCount) bytes, got \(actual)"
        case .invalidMagic:
            return "invalid QMEH packet magic"
        case .emptyPayload:
            return "QMEH encoded frame payload must not be empty"
        case .payloadTooLarge(let size):
            return "QMEH payload length \(size) exceeds maximum \(QmehFrameCodec.maxPayloadBytes)"
        case .truncatedPayload(let expected, let actual):
            return "truncated QMEH payload: expected \(expected) bytes, got \(actual)"
        case .truncatedNalLengthPrefix(let offset, let remaining):
            return "truncated AVCC/HVCC NAL length prefix at offset \(offset) (\(remaining) bytes remaining)"
        case .zeroLengthNalUnit(let offset):
            return "invalid zero-length AVCC/HVCC NAL unit at offset \(offset)"
        case .truncatedNalUnit(let offset, let declared, let remaining):
            return "truncated AVCC/HVCC NAL unit at offset \(offset): declared \(declared) bytes, \(remaining) remaining"
        }
    }
}

/// A single encoded H.264 or HEVC Annex-B Access Unit transported over the `QMEH` stdout wire
/// protocol (matching `crates/quickmote-capture/src/wayland_encoded.rs` byte-for-byte).
public struct QmehFramePacket: Equatable, Sendable {
    public let isKeyframe: Bool
    public let isHevc: Bool
    public let captureUs: UInt64
    public let encodeUs: UInt64
    public let payload: Data

    public init(
        isKeyframe: Bool,
        isHevc: Bool,
        captureUs: UInt64,
        encodeUs: UInt64,
        payload: Data
    ) {
        self.isKeyframe = isKeyframe
        self.isHevc = isHevc
        self.captureUs = captureUs
        self.encodeUs = encodeUs
        self.payload = payload
    }
}

/// Encoder/decoder for the 28-byte little-endian `QMEH` binary wire protocol, `READY_ENCODED`
/// control line formatting, and AVCC/HVCC-to-Annex-B NAL conversion.
public enum QmehFrameCodec {
    /// Four-byte ASCII magic (`"QMEH"`).
    public static let magic: [UInt8] = [0x51, 0x4D, 0x45, 0x48]

    /// Fixed little-endian header length in bytes (`4B magic + 4B flags + 8B capture_us + 8B encode_us + 4B payload_len`).
    public static let headerByteCount: Int = 28

    /// Flag bit indicating a keyframe (IDR / IRAP / non-delta unit).
    public static let flagKeyframe: UInt32 = 0x01

    /// Flag bit indicating an HEVC (H.265) Annex-B Access Unit instead of H.264.
    public static let flagHevc: UInt32 = 0x02

    /// Maximum permitted encoded Access Unit payload length (16 MiB).
    public static let maxPayloadBytes: UInt32 = 16 * 1024 * 1024

    /// Four-byte Annex-B NAL unit start code (`00 00 00 01`).
    public static let annexBStartCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

    /// Encodes a [`QmehFramePacket`] into the exact 28-byte little-endian `QMEH` wire format.
    public static func encode(_ packet: QmehFramePacket) throws -> Data {
        guard !packet.payload.isEmpty else {
            throw QmehCodecError.emptyPayload
        }
        guard packet.payload.count <= Int(maxPayloadBytes) else {
            throw QmehCodecError.payloadTooLarge(UInt32(clamping: packet.payload.count))
        }

        var flags: UInt32 = 0
        if packet.isKeyframe {
            flags |= flagKeyframe
        }
        if packet.isHevc {
            flags |= flagHevc
        }

        var buffer = Data()
        buffer.reserveCapacity(headerByteCount + packet.payload.count)
        buffer.append(contentsOf: magic)
        appendLittleEndian(flags, to: &buffer)
        appendLittleEndian(packet.captureUs, to: &buffer)
        appendLittleEndian(packet.encodeUs, to: &buffer)
        appendLittleEndian(UInt32(packet.payload.count), to: &buffer)
        buffer.append(packet.payload)
        return buffer
    }

    /// Decodes a single `QMEH` packet from the start of `bytes`.
    public static func decode(_ bytes: Data) throws -> (packet: QmehFramePacket, consumed: Int) {
        guard bytes.count >= headerByteCount else {
            throw QmehCodecError.truncatedHeader(actual: bytes.count)
        }

        let start = bytes.startIndex
        guard bytes[start] == magic[0],
              bytes[start + 1] == magic[1],
              bytes[start + 2] == magic[2],
              bytes[start + 3] == magic[3]
        else {
            throw QmehCodecError.invalidMagic
        }

        let flags = readLittleEndianUInt32(bytes, offset: 4)
        let captureUs = readLittleEndianUInt64(bytes, offset: 8)
        let encodeUs = readLittleEndianUInt64(bytes, offset: 16)
        let payloadLen = readLittleEndianUInt32(bytes, offset: 24)

        guard payloadLen > 0 else {
            throw QmehCodecError.emptyPayload
        }
        guard payloadLen <= maxPayloadBytes else {
            throw QmehCodecError.payloadTooLarge(payloadLen)
        }

        let payloadCount = Int(payloadLen)
        let totalBytes = headerByteCount + payloadCount
        guard bytes.count >= totalBytes else {
            throw QmehCodecError.truncatedPayload(
                expected: payloadCount,
                actual: bytes.count - headerByteCount
            )
        }

        let payload = Data(bytes[(start + headerByteCount)..<(start + totalBytes)])
        let packet = QmehFramePacket(
            isKeyframe: (flags & flagKeyframe) != 0,
            isHevc: (flags & flagHevc) != 0,
            captureUs: captureUs,
            encodeUs: encodeUs,
            payload: payload
        )
        return (packet, totalBytes)
    }

    /// Formats the startup `READY_ENCODED` control line sent to `stderr` in `--encode` mode.
    public static func formatReadyEncodedLine(
        width: UInt32,
        height: UInt32,
        fps: UInt32,
        codec: String,
        displayId: UInt32,
        displays: Int,
        scale: Double,
        hardwareAccelerated: Bool
    ) -> String {
        let hwStr = hardwareAccelerated ? "true" : "false"
        return "READY_ENCODED width=\(width) height=\(height) fps=\(fps) codec=\(codec) display_id=\(displayId) displays=\(displays) scale=\(scale) hw=\(hwStr)"
    }

    /// Converts 4-byte big-endian length-prefixed AVCC/HVCC NAL units into an Annex-B byte stream
    /// (`00 00 00 01` start codes), prepending any non-empty parameter sets (VPS/SPS/PPS) first and
    /// stripping filler data NAL units (HEVC FD_NUT type 38 / H.264 filler data type 12).
    public static func convertLengthPrefixedToAnnexB(
        _ lengthPrefixed: Data,
        parameterSets: [Data] = [],
        isHevc: Bool
    ) throws -> Data {
        var extraBytes = 0
        for ps in parameterSets where !ps.isEmpty {
            extraBytes += annexBStartCode.count + ps.count
        }
        var output = Data()
        output.reserveCapacity(lengthPrefixed.count + extraBytes)

        for ps in parameterSets where !ps.isEmpty {
            output.append(contentsOf: annexBStartCode)
            output.append(ps)
        }

        let start = lengthPrefixed.startIndex
        let total = lengthPrefixed.count
        var offset = 0

        while offset < total {
            let remaining = total - offset
            guard remaining >= 4 else {
                throw QmehCodecError.truncatedNalLengthPrefix(offset: offset, remaining: remaining)
            }
            let idx = start + offset
            let nalLen = Int(
                (UInt32(lengthPrefixed[idx]) << 24)
                    | (UInt32(lengthPrefixed[idx + 1]) << 16)
                    | (UInt32(lengthPrefixed[idx + 2]) << 8)
                    | UInt32(lengthPrefixed[idx + 3])
            )
            offset += 4

            guard nalLen > 0 else {
                throw QmehCodecError.zeroLengthNalUnit(offset: offset)
            }
            let payloadRemaining = total - offset
            guard nalLen <= payloadRemaining else {
                throw QmehCodecError.truncatedNalUnit(
                    offset: offset,
                    declared: nalLen,
                    remaining: payloadRemaining
                )
            }

            let nalStart = start + offset
            let firstByte = lengthPrefixed[nalStart]
            let isFiller = isHevc
                ? ((firstByte >> 1) & 0x3F) == 38
                : (firstByte & 0x1F) == 12
            if isFiller {
                offset += nalLen
                continue
            }

            output.append(contentsOf: annexBStartCode)
            output.append(lengthPrefixed[nalStart..<(nalStart + nalLen)])
            offset += nalLen
        }

        return output
    }

    private static func appendLittleEndian(_ value: UInt32, to data: inout Data) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }

    private static func appendLittleEndian(_ value: UInt64, to data: inout Data) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }

    private static func readLittleEndianUInt32(_ data: Data, offset: Int) -> UInt32 {
        let idx = data.startIndex + offset
        return UInt32(data[idx])
            | (UInt32(data[idx + 1]) << 8)
            | (UInt32(data[idx + 2]) << 16)
            | (UInt32(data[idx + 3]) << 24)
    }

    private static func readLittleEndianUInt64(_ data: Data, offset: Int) -> UInt64 {
        let low = UInt64(readLittleEndianUInt32(data, offset: offset))
        let high = UInt64(readLittleEndianUInt32(data, offset: offset + 4))
        return low | (high << 32)
    }
}
