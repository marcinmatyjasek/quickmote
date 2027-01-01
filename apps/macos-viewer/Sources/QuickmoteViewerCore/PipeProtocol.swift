import Foundation

/// Wire-format constants for the Quickmote M2 stdin binary pipe protocol.
public enum PipeProtocolConstants {
    public static let headerByteCount = 8
    public static let frameHeaderByteCount = 24
    public static let h264HeaderByteCount = 36
    public static let audioHeaderByteCount = 24
    public static let audioMetadataByteCount = 16
    public static let maxFramePayloadBytes: UInt32 = 64 * 1024 * 1024
    public static let maxH264PayloadBytes: UInt32 = 16 * 1024 * 1024
    public static let maxAudioPayloadBytes: UInt32 = 4096
    public static let maxJsonPayloadBytes: UInt32 = 1 * 1024 * 1024

    public static let minAudioSampleRateHz: UInt32 = 8_000
    public static let maxAudioSampleRateHz: UInt32 = 192_000
    public static let minAudioChannels: UInt8 = 1
    public static let maxAudioChannels: UInt8 = 8
    public static let audioCodecOpus: UInt8 = 1

    public static let frameMagic = "QM2F"
    public static let h264FrameMagic = "QM2H"
    public static let audioMagic = "QM2A"
    public static let telemetryMagic = "QM2M"
    public static let endOfStreamMagic = "QM2E"

    public static let h264FlagKeyframe: UInt32 = 0x01
    public static let h264FlagHevc: UInt32 = 0x02
}

/// Compressed audio packet received over `"QM2A"` pipe packets (e.g. raw Opus frames).
public struct AudioPacket: Equatable, Sendable {
    public let sequence: UInt64
    public let sampleRateHz: UInt32
    public let channels: UInt8
    public let codec: UInt8
    public let payload: Data

    public init(
        sequence: UInt64,
        sampleRateHz: UInt32,
        channels: UInt8,
        codec: UInt8 = PipeProtocolConstants.audioCodecOpus,
        payload: Data
    ) {
        self.sequence = sequence
        self.sampleRateHz = sampleRateHz
        self.channels = channels
        self.codec = codec
        self.payload = payload
    }
}

/// Decoded messages produced by `PipeFrameDecoder`.
public enum PipeMessage: Equatable, Sendable {
    case frame(VideoFramePacket)
    case h264Frame(H264FramePacket)
    case audio(AudioPacket)
    case telemetry(TelemetrySnapshot)
    case endOfStream
}

/// Protocol violations detected while encoding or decoding pipe messages.
public enum PipeProtocolError: Error, Equatable, CustomStringConvertible, Sendable {
    case invalidMagic(String)
    case payloadTooLarge(magic: String, length: UInt32, limit: UInt32)
    case nonEmptyEndOfStream(length: UInt32)
    case frameHeaderTooShort(length: UInt32)
    case h264HeaderTooShort(length: UInt32)
    case emptyH264Payload
    case emptyAudioPayload
    case invalidAudioSampleRate(UInt32)
    case invalidAudioChannelCount(UInt8)
    case invalidFrameDimensions(width: UInt32, height: UInt32)
    case pixelByteCountMismatch(expected: UInt64, actual: UInt64)
    case invalidTelemetryJson(String)

    public var description: String {
        switch self {
        case .invalidMagic(let magic):
            return "Invalid pipe message magic: '\(magic)'"
        case .payloadTooLarge(let magic, let length, let limit):
            return "Payload for '\(magic)' exceeds limit (\(length) > \(limit) bytes)"
        case .nonEmptyEndOfStream(let length):
            return "End-of-stream packet 'QM2E' must have zero payload length, got \(length)"
        case .frameHeaderTooShort(let length):
            return "Frame packet 'QM2F' payload (\(length) bytes) is shorter than 24-byte frame header"
        case .h264HeaderTooShort(let length):
            return "H.264 frame packet 'QM2H' payload (\(length) bytes) is shorter than 36-byte H.264 header"
        case .emptyH264Payload:
            return "H.264 frame packet 'QM2H' must include at least 1 byte of Annex-B data"
        case .emptyAudioPayload:
            return "Audio packet 'QM2A' must include at least 1 byte of audio payload"
        case .invalidAudioSampleRate(let sampleRateHz):
            return "Invalid audio sample rate: \(sampleRateHz) Hz (expected \(PipeProtocolConstants.minAudioSampleRateHz)...\(PipeProtocolConstants.maxAudioSampleRateHz))"
        case .invalidAudioChannelCount(let channels):
            return "Invalid audio channel count: \(channels) (expected \(PipeProtocolConstants.minAudioChannels)...\(PipeProtocolConstants.maxAudioChannels))"
        case .invalidFrameDimensions(let width, let height):
            return "Invalid frame dimensions: \(width)x\(height)"
        case .pixelByteCountMismatch(let expected, let actual):
            return "Frame pixel byte count mismatch: expected \(expected), got \(actual)"
        case .invalidTelemetryJson(let reason):
            return "Invalid telemetry JSON payload: \(reason)"
        }
    }
}

/// Encodes `PipeMessage` values into the M2 big-endian binary pipe wire format.
public enum PipeMessageEncoder {
    public static func encode(_ message: PipeMessage) throws -> Data {
        switch message {
        case .frame(let packet):
            guard packet.width > 0, packet.height > 0 else {
                throw PipeProtocolError.invalidFrameDimensions(width: packet.width, height: packet.height)
            }
            let expectedPixels = try expectedPixelByteCount(width: packet.width, height: packet.height)
            let actualPixels = UInt64(packet.bgraData.count)
            guard actualPixels == expectedPixels else {
                throw PipeProtocolError.pixelByteCountMismatch(expected: expectedPixels, actual: actualPixels)
            }
            let payloadLenU64 = UInt64(PipeProtocolConstants.frameHeaderByteCount) + actualPixels
            guard payloadLenU64 <= UInt64(PipeProtocolConstants.maxFramePayloadBytes) else {
                let clamped = UInt32(min(payloadLenU64, UInt64(UInt32.max)))
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.frameMagic,
                    length: clamped,
                    limit: PipeProtocolConstants.maxFramePayloadBytes
                )
            }
            let payloadLen = UInt32(payloadLenU64)

            var out = Data()
            out.reserveCapacity(PipeProtocolConstants.headerByteCount + Int(payloadLen))
            out.append(contentsOf: PipeProtocolConstants.frameMagic.utf8)
            appendBigEndian(payloadLen, to: &out)
            appendBigEndian(packet.sequence, to: &out)
            appendBigEndian(packet.width, to: &out)
            appendBigEndian(packet.height, to: &out)
            appendBigEndian(packet.captureToDecodeUs, to: &out)
            out.append(packet.bgraData)
            return out

        case .h264Frame(let packet):
            return try encodeH264Frame(packet)

        case .audio(let packet):
            return try encodeAudio(packet)

        case .telemetry(let snapshot):
            let jsonData: Data
            do {
                jsonData = try JSONEncoder().encode(snapshot)
            } catch {
                throw PipeProtocolError.invalidTelemetryJson(error.localizedDescription)
            }
            guard jsonData.count <= Int(PipeProtocolConstants.maxJsonPayloadBytes) else {
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.telemetryMagic,
                    length: UInt32(min(jsonData.count, Int(UInt32.max))),
                    limit: PipeProtocolConstants.maxJsonPayloadBytes
                )
            }
            var out = Data()
            out.reserveCapacity(PipeProtocolConstants.headerByteCount + jsonData.count)
            out.append(contentsOf: PipeProtocolConstants.telemetryMagic.utf8)
            appendBigEndian(UInt32(jsonData.count), to: &out)
            out.append(jsonData)
            return out

        case .endOfStream:
            var out = Data()
            out.reserveCapacity(PipeProtocolConstants.headerByteCount)
            out.append(contentsOf: PipeProtocolConstants.endOfStreamMagic.utf8)
            appendBigEndian(UInt32(0), to: &out)
            return out
        }
    }

    public static func encodeH264Frame(_ packet: H264FramePacket) throws -> Data {
        guard packet.width > 0, packet.height > 0 else {
            throw PipeProtocolError.invalidFrameDimensions(width: packet.width, height: packet.height)
        }
        guard !packet.annexBData.isEmpty else {
            throw PipeProtocolError.emptyH264Payload
        }
        let payloadLenU64 = UInt64(PipeProtocolConstants.h264HeaderByteCount) + UInt64(packet.annexBData.count)
        guard payloadLenU64 <= UInt64(PipeProtocolConstants.maxH264PayloadBytes) else {
            let clamped = UInt32(min(payloadLenU64, UInt64(UInt32.max)))
            throw PipeProtocolError.payloadTooLarge(
                magic: PipeProtocolConstants.h264FrameMagic,
                length: clamped,
                limit: PipeProtocolConstants.maxH264PayloadBytes
            )
        }
        let payloadLen = UInt32(payloadLenU64)
        var flags: UInt32 = packet.isKeyframe ? PipeProtocolConstants.h264FlagKeyframe : 0
        if packet.isHevc {
            flags |= PipeProtocolConstants.h264FlagHevc
        }

        var out = Data()
        out.reserveCapacity(PipeProtocolConstants.headerByteCount + Int(payloadLen))
        out.append(contentsOf: PipeProtocolConstants.h264FrameMagic.utf8)
        appendBigEndian(payloadLen, to: &out)
        appendBigEndian(packet.sequence, to: &out)
        appendBigEndian(packet.width, to: &out)
        appendBigEndian(packet.height, to: &out)
        appendBigEndian(flags, to: &out)
        appendBigEndian(packet.captureUs, to: &out)
        appendBigEndian(packet.encodeUs, to: &out)
        out.append(packet.annexBData)
        return out
    }

    public static func encodeAudio(_ packet: AudioPacket) throws -> Data {
        guard !packet.payload.isEmpty else {
            throw PipeProtocolError.emptyAudioPayload
        }
        guard packet.payload.count <= Int(PipeProtocolConstants.maxAudioPayloadBytes) else {
            let clamped = UInt32(min(packet.payload.count, Int(UInt32.max)))
            throw PipeProtocolError.payloadTooLarge(
                magic: PipeProtocolConstants.audioMagic,
                length: clamped,
                limit: PipeProtocolConstants.maxAudioPayloadBytes
            )
        }
        guard (PipeProtocolConstants.minAudioSampleRateHz...PipeProtocolConstants.maxAudioSampleRateHz)
            .contains(packet.sampleRateHz)
        else {
            throw PipeProtocolError.invalidAudioSampleRate(packet.sampleRateHz)
        }
        guard (PipeProtocolConstants.minAudioChannels...PipeProtocolConstants.maxAudioChannels)
            .contains(packet.channels)
        else {
            throw PipeProtocolError.invalidAudioChannelCount(packet.channels)
        }

        let payloadLen = UInt32(packet.payload.count)
        var out = Data()
        out.reserveCapacity(PipeProtocolConstants.audioHeaderByteCount + packet.payload.count)
        out.append(contentsOf: PipeProtocolConstants.audioMagic.utf8)
        appendBigEndian(payloadLen, to: &out)
        appendBigEndian(packet.sequence, to: &out)
        appendBigEndian(packet.sampleRateHz, to: &out)
        out.append(packet.channels)
        out.append(packet.codec)
        appendBigEndian(UInt16(0), to: &out)
        out.append(packet.payload)
        return out
    }

    private static func appendBigEndian(_ value: UInt16, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func appendBigEndian(_ value: UInt32, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func appendBigEndian(_ value: UInt64, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }
}

/// Incremental streaming parser for the Quickmote M2 binary pipe protocol.
public struct PipeFrameDecoder: Sendable {
    private enum PacketKind {
        case frame
        case h264Frame
        case audio
        case telemetry
        case endOfStream
    }

    private var buffer = Data()
    private var readOffset = 0

    public init() {}

    /// Number of unconsumed bytes currently retained in the internal stream buffer.
    public var bufferedByteCount: Int {
        buffer.count - readOffset
    }

    /// Appends raw bytes from an `UnsafeRawBufferPointer` directly into the internal stream buffer
    /// without an intermediate `Data` copy, returning all complete decoded messages available.
    public mutating func append(_ bytes: UnsafeRawBufferPointer) throws -> [PipeMessage] {
        if let baseAddress = bytes.baseAddress, !bytes.isEmpty {
            buffer.append(baseAddress.assumingMemoryBound(to: UInt8.self), count: bytes.count)
        }
        return try drainDecodedMessages()
    }

    /// Appends an arbitrary chunk of bytes from the stream and returns all complete
    /// decoded messages available.
    public mutating func append(_ data: Data) throws -> [PipeMessage] {
        if !data.isEmpty {
            buffer.append(data)
        }
        return try drainDecodedMessages()
    }

    private mutating func drainDecodedMessages() throws -> [PipeMessage] {
        var messages: [PipeMessage] = []

        while bufferedByteCount >= PipeProtocolConstants.headerByteCount {
            let headerStart = readOffset
            let kind = try parseMagic(at: headerStart)
            let payloadLen = readBigEndianUInt32(at: headerStart + 4)

            // Validate header constraints immediately before waiting for payload bytes.
            try validateHeader(kind: kind, payloadLength: payloadLen)

            let headerBytes: Int
            if kind == .audio {
                headerBytes = PipeProtocolConstants.audioHeaderByteCount
                if bufferedByteCount < headerBytes {
                    break
                }
                try validateAudioHeaderMetadata(at: headerStart)
            } else {
                headerBytes = PipeProtocolConstants.headerByteCount
            }

            let totalMessageBytes = headerBytes + Int(payloadLen)
            if bufferedByteCount < totalMessageBytes {
                break
            }

            let payloadStart = headerStart + headerBytes
            let payloadEnd = payloadStart + Int(payloadLen)

            let message: PipeMessage
            switch kind {
            case .frame:
                message = try decodeFramePayload(start: payloadStart, length: Int(payloadLen))
            case .h264Frame:
                message = try decodeH264FramePayload(start: payloadStart, length: Int(payloadLen))
            case .audio:
                message = decodeAudioPacket(
                    headerStart: headerStart,
                    payloadStart: payloadStart,
                    payloadEnd: payloadEnd
                )
            case .telemetry:
                let jsonSlice = buffer.subdata(in: payloadStart..<payloadEnd)
                message = try decodeTelemetryPayload(jsonSlice)
            case .endOfStream:
                message = .endOfStream
            }

            readOffset = payloadEnd
            messages.append(message)
        }

        compactBufferIfNeeded()
        return messages
    }

    private func parseMagic(at offset: Int) throws -> PacketKind {
        let b0 = buffer[offset]
        let b1 = buffer[offset + 1]
        let b2 = buffer[offset + 2]
        let b3 = buffer[offset + 3]

        // ASCII 'Q' = 0x51, 'M' = 0x4D, '2' = 0x32
        if b0 == 0x51 && b1 == 0x4D && b2 == 0x32 {
            switch b3 {
            case 0x46: // 'F'
                return .frame
            case 0x48: // 'H'
                return .h264Frame
            case 0x41: // 'A'
                return .audio
            case 0x4D: // 'M'
                return .telemetry
            case 0x45: // 'E'
                return .endOfStream
            default:
                break
            }
        }

        let bytes = [b0, b1, b2, b3]
        let rendered = String(bytes: bytes, encoding: .ascii)
            ?? bytes.map { String(format: "%02X", $0) }.joined()
        throw PipeProtocolError.invalidMagic(rendered)
    }

    private func validateHeader(kind: PacketKind, payloadLength: UInt32) throws {
        switch kind {
        case .frame:
            if payloadLength > PipeProtocolConstants.maxFramePayloadBytes {
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.frameMagic,
                    length: payloadLength,
                    limit: PipeProtocolConstants.maxFramePayloadBytes
                )
            }
            if payloadLength < UInt32(PipeProtocolConstants.frameHeaderByteCount) {
                throw PipeProtocolError.frameHeaderTooShort(length: payloadLength)
            }

        case .h264Frame:
            if payloadLength > PipeProtocolConstants.maxH264PayloadBytes {
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.h264FrameMagic,
                    length: payloadLength,
                    limit: PipeProtocolConstants.maxH264PayloadBytes
                )
            }
            if payloadLength < UInt32(PipeProtocolConstants.h264HeaderByteCount) {
                throw PipeProtocolError.h264HeaderTooShort(length: payloadLength)
            }
            if payloadLength == UInt32(PipeProtocolConstants.h264HeaderByteCount) {
                throw PipeProtocolError.emptyH264Payload
            }

        case .audio:
            if payloadLength == 0 {
                throw PipeProtocolError.emptyAudioPayload
            }
            if payloadLength > PipeProtocolConstants.maxAudioPayloadBytes {
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.audioMagic,
                    length: payloadLength,
                    limit: PipeProtocolConstants.maxAudioPayloadBytes
                )
            }

        case .telemetry:
            if payloadLength > PipeProtocolConstants.maxJsonPayloadBytes {
                throw PipeProtocolError.payloadTooLarge(
                    magic: PipeProtocolConstants.telemetryMagic,
                    length: payloadLength,
                    limit: PipeProtocolConstants.maxJsonPayloadBytes
                )
            }

        case .endOfStream:
            if payloadLength != 0 {
                throw PipeProtocolError.nonEmptyEndOfStream(length: payloadLength)
            }
        }
    }

    private func decodeFramePayload(start: Int, length: Int) throws -> PipeMessage {
        let sequence = readBigEndianUInt64(at: start)
        let width = readBigEndianUInt32(at: start + 8)
        let height = readBigEndianUInt32(at: start + 12)
        let captureToDecodeUs = readBigEndianUInt64(at: start + 16)

        guard width > 0, height > 0 else {
            throw PipeProtocolError.invalidFrameDimensions(width: width, height: height)
        }

        let expectedPixels = try expectedPixelByteCount(width: width, height: height)
        let actualPixels = UInt64(length - PipeProtocolConstants.frameHeaderByteCount)
        guard actualPixels == expectedPixels else {
            throw PipeProtocolError.pixelByteCountMismatch(expected: expectedPixels, actual: actualPixels)
        }

        let pixelStart = start + PipeProtocolConstants.frameHeaderByteCount
        let pixelEnd = start + length
        let bgraData = buffer.subdata(in: pixelStart..<pixelEnd)

        return .frame(
            VideoFramePacket(
                sequence: sequence,
                width: width,
                height: height,
                captureToDecodeUs: captureToDecodeUs,
                bgraData: bgraData
            )
        )
    }

    private func decodeH264FramePayload(start: Int, length: Int) throws -> PipeMessage {
        let sequence = readBigEndianUInt64(at: start)
        let width = readBigEndianUInt32(at: start + 8)
        let height = readBigEndianUInt32(at: start + 12)
        let flags = readBigEndianUInt32(at: start + 16)
        let captureUs = readBigEndianUInt64(at: start + 20)
        let encodeUs = readBigEndianUInt64(at: start + 28)

        guard width > 0, height > 0 else {
            throw PipeProtocolError.invalidFrameDimensions(width: width, height: height)
        }

        let annexBStart = start + PipeProtocolConstants.h264HeaderByteCount
        let annexBEnd = start + length
        guard annexBEnd > annexBStart else {
            throw PipeProtocolError.emptyH264Payload
        }

        let annexBData = buffer.subdata(in: annexBStart..<annexBEnd)
        let isKeyframe = (flags & PipeProtocolConstants.h264FlagKeyframe) != 0
        let isHevc = (flags & PipeProtocolConstants.h264FlagHevc) != 0

        return .h264Frame(
            H264FramePacket(
                sequence: sequence,
                width: width,
                height: height,
                isKeyframe: isKeyframe,
                captureUs: captureUs,
                encodeUs: encodeUs,
                annexBData: annexBData,
                isHevc: isHevc
            )
        )
    }

    private func validateAudioHeaderMetadata(at headerStart: Int) throws {
        let sampleRateHz = readBigEndianUInt32(at: headerStart + 16)
        guard (PipeProtocolConstants.minAudioSampleRateHz...PipeProtocolConstants.maxAudioSampleRateHz)
            .contains(sampleRateHz)
        else {
            throw PipeProtocolError.invalidAudioSampleRate(sampleRateHz)
        }
        let channels = buffer[headerStart + 20]
        guard (PipeProtocolConstants.minAudioChannels...PipeProtocolConstants.maxAudioChannels)
            .contains(channels)
        else {
            throw PipeProtocolError.invalidAudioChannelCount(channels)
        }
    }

    private func decodeAudioPacket(headerStart: Int, payloadStart: Int, payloadEnd: Int) -> PipeMessage {
        let sequence = readBigEndianUInt64(at: headerStart + 8)
        let sampleRateHz = readBigEndianUInt32(at: headerStart + 16)
        let channels = buffer[headerStart + 20]
        let codec = buffer[headerStart + 21]
        // bytes 22..24 are reserved (u16 big-endian)
        let payload = buffer.subdata(in: payloadStart..<payloadEnd)
        return .audio(
            AudioPacket(
                sequence: sequence,
                sampleRateHz: sampleRateHz,
                channels: channels,
                codec: codec,
                payload: payload
            )
        )
    }

    private func decodeTelemetryPayload(_ data: Data) throws -> PipeMessage {
        do {
            let snapshot = try JSONDecoder().decode(TelemetrySnapshot.self, from: data)
            return .telemetry(snapshot)
        } catch {
            throw PipeProtocolError.invalidTelemetryJson(error.localizedDescription)
        }
    }

    private func readBigEndianUInt32(at offset: Int) -> UInt32 {
        (UInt32(buffer[offset]) << 24)
            | (UInt32(buffer[offset + 1]) << 16)
            | (UInt32(buffer[offset + 2]) << 8)
            | UInt32(buffer[offset + 3])
    }

    private func readBigEndianUInt64(at offset: Int) -> UInt64 {
        (UInt64(readBigEndianUInt32(at: offset)) << 32)
            | UInt64(readBigEndianUInt32(at: offset + 4))
    }

    private mutating func compactBufferIfNeeded() {
        if readOffset == 0 {
            return
        }
        if readOffset >= buffer.count {
            buffer.removeAll(keepingCapacity: true)
            readOffset = 0
        } else if readOffset >= 65_536 {
            buffer = buffer.subdata(in: readOffset..<buffer.count)
            readOffset = 0
        }
    }
}

private func expectedPixelByteCount(width: UInt32, height: UInt32) throws -> UInt64 {
    let (pixels, overflow1) = UInt64(width).multipliedReportingOverflow(by: UInt64(height))
    guard !overflow1 else {
        throw PipeProtocolError.invalidFrameDimensions(width: width, height: height)
    }
    let (bytes, overflow2) = pixels.multipliedReportingOverflow(by: 4)
    guard !overflow2 else {
        throw PipeProtocolError.invalidFrameDimensions(width: width, height: height)
    }
    return bytes
}
