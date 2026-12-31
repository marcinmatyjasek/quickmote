import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class PipeProtocolTests: XCTestCase {
    private func appendBigEndianUInt32(_ value: UInt32, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private func appendBigEndianUInt64(_ value: UInt64, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    func testDecodesRawBigEndianWireBytesForFrameTelemetryAndEndOfStream() throws {
        // Construct exact wire bytes by hand according to the contract.
        var wire = Data()

        // 1. QM2F: 2x1 frame (8 bytes of BGRA), sequence=7, capture_to_decode_us=12345
        let pixels = Data([10, 20, 30, 255, 40, 50, 60, 255])
        wire.append(contentsOf: "QM2F".utf8)
        appendBigEndianUInt32(UInt32(24 + pixels.count), to: &wire)
        appendBigEndianUInt64(7, to: &wire)
        appendBigEndianUInt32(2, to: &wire)
        appendBigEndianUInt32(1, to: &wire)
        appendBigEndianUInt64(12_345, to: &wire)
        wire.append(pixels)

        // 2. QM2M: UTF-8 JSON snapshot
        let jsonData = Data(#"{"width":1920,"height":1080,"fps":60.0,"codec":"H.264","hardware_accelerated":true,"status_text":"OK"}"#.utf8)
        wire.append(contentsOf: "QM2M".utf8)
        appendBigEndianUInt32(UInt32(jsonData.count), to: &wire)
        wire.append(jsonData)

        // 3. QM2E: empty end-of-stream packet
        wire.append(contentsOf: "QM2E".utf8)
        appendBigEndianUInt32(0, to: &wire)

        var decoder = PipeFrameDecoder()
        let messages = try decoder.append(wire)

        XCTAssertEqual(messages.count, 3)
        XCTAssertEqual(decoder.bufferedByteCount, 0)

        guard case .frame(let frame) = messages[0] else {
            return XCTFail("Expected frame message first")
        }
        XCTAssertEqual(frame.sequence, 7)
        XCTAssertEqual(frame.width, 2)
        XCTAssertEqual(frame.height, 1)
        XCTAssertEqual(frame.captureToDecodeUs, 12_345)
        XCTAssertEqual(frame.bgraData, pixels)

        guard case .telemetry(let telemetry) = messages[1] else {
            return XCTFail("Expected telemetry message second")
        }
        XCTAssertEqual(telemetry.width, 1920)
        XCTAssertEqual(telemetry.height, 1080)
        XCTAssertEqual(telemetry.fps, 60.0)
        XCTAssertEqual(telemetry.codec, "H.264")
        XCTAssertEqual(telemetry.hardwareAccelerated, true)
        XCTAssertEqual(telemetry.statusText, "OK")

        XCTAssertEqual(messages[2], .endOfStream)
    }

    func testStreamingDecoderHandlesByteByByteAndArbitraryChunkSplits() throws {
        let frame1 = VideoFramePacket(
            sequence: 1,
            width: 3,
            height: 2,
            captureToDecodeUs: 500,
            bgraData: Data(repeating: 0xAB, count: 3 * 2 * 4)
        )
        let telemetry = TelemetrySnapshot(
            width: 3,
            height: 2,
            fps: 60.0,
            codec: "H.264",
            decoderBackend: "VideoToolbox",
            hardwareAccelerated: true,
            statusText: "Streaming"
        )
        let frame2 = VideoFramePacket(
            sequence: 2,
            width: 1,
            height: 1,
            captureToDecodeUs: 750,
            bgraData: Data([1, 2, 3, 255])
        )

        var stream = Data()
        stream.append(try PipeMessageEncoder.encode(.telemetry(telemetry)))
        stream.append(try PipeMessageEncoder.encode(.frame(frame1)))
        stream.append(try PipeMessageEncoder.encode(.frame(frame2)))
        stream.append(try PipeMessageEncoder.encode(.endOfStream))

        // Feed 1 byte at a time.
        var byteDecoder = PipeFrameDecoder()
        var decodedOneByOne: [PipeMessage] = []
        for byte in stream {
            decodedOneByOne.append(contentsOf: try byteDecoder.append(Data([byte])))
        }
        XCTAssertEqual(decodedOneByOne, [.telemetry(telemetry), .frame(frame1), .frame(frame2), .endOfStream])
        XCTAssertEqual(byteDecoder.bufferedByteCount, 0)

        // Feed irregular prime-sized chunks (7 bytes each).
        var chunkDecoder = PipeFrameDecoder()
        var decodedChunks: [PipeMessage] = []
        var offset = 0
        while offset < stream.count {
            let end = min(offset + 7, stream.count)
            decodedChunks.append(contentsOf: try chunkDecoder.append(stream.subdata(in: offset..<end)))
            offset = end
        }
        XCTAssertEqual(decodedChunks, [.telemetry(telemetry), .frame(frame1), .frame(frame2), .endOfStream])
        XCTAssertEqual(chunkDecoder.bufferedByteCount, 0)
    }

    func testRejectsInvalidMagic() {
        var header = Data("BAD!".utf8)
        appendBigEndianUInt32(0, to: &header)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(header)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidMagic("BAD!"))
        }
    }

    func testRejectsOversizedFramePayloadImmediatelyOnHeader() {
        var header = Data("QM2F".utf8)
        appendBigEndianUInt32(PipeProtocolConstants.maxFramePayloadBytes + 1, to: &header)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(header)) { error in
            XCTAssertEqual(
                error as? PipeProtocolError,
                .payloadTooLarge(
                    magic: "QM2F",
                    length: PipeProtocolConstants.maxFramePayloadBytes + 1,
                    limit: PipeProtocolConstants.maxFramePayloadBytes
                )
            )
        }
    }

    func testRejectsOversizedJsonPayloadImmediatelyOnHeader() {
        var header = Data("QM2M".utf8)
        appendBigEndianUInt32(PipeProtocolConstants.maxJsonPayloadBytes + 1, to: &header)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(header)) { error in
            XCTAssertEqual(
                error as? PipeProtocolError,
                .payloadTooLarge(
                    magic: "QM2M",
                    length: PipeProtocolConstants.maxJsonPayloadBytes + 1,
                    limit: PipeProtocolConstants.maxJsonPayloadBytes
                )
            )
        }
    }

    func testRejectsEndOfStreamWithNonZeroPayload() {
        var header = Data("QM2E".utf8)
        appendBigEndianUInt32(4, to: &header)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(header)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .nonEmptyEndOfStream(length: 4))
        }
    }

    func testRejectsFramePayloadShorterThanFrameHeader() {
        var header = Data("QM2F".utf8)
        appendBigEndianUInt32(16, to: &header)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(header)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .frameHeaderTooShort(length: 16))
        }
    }

    func testRejectsZeroDimensionsAndMismatchedPixelByteCount() {
        // Zero width
        var zeroWidthWire = Data("QM2F".utf8)
        appendBigEndianUInt32(24, to: &zeroWidthWire)
        appendBigEndianUInt64(1, to: &zeroWidthWire)
        appendBigEndianUInt32(0, to: &zeroWidthWire)
        appendBigEndianUInt32(10, to: &zeroWidthWire)
        appendBigEndianUInt64(0, to: &zeroWidthWire)

        var decoder1 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder1.append(zeroWidthWire)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidFrameDimensions(width: 0, height: 10))
        }

        // Mismatched pixel byte count (claims 2x2 = 16 bytes, supplies 4 bytes)
        var mismatchWire = Data("QM2F".utf8)
        appendBigEndianUInt32(28, to: &mismatchWire)
        appendBigEndianUInt64(1, to: &mismatchWire)
        appendBigEndianUInt32(2, to: &mismatchWire)
        appendBigEndianUInt32(2, to: &mismatchWire)
        appendBigEndianUInt64(0, to: &mismatchWire)
        mismatchWire.append(Data([0, 0, 0, 255]))

        var decoder2 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder2.append(mismatchWire)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .pixelByteCountMismatch(expected: 16, actual: 4))
        }

        // Dimension overflow (UInt32.max x UInt32.max)
        var overflowWire = Data("QM2F".utf8)
        appendBigEndianUInt32(24, to: &overflowWire)
        appendBigEndianUInt64(1, to: &overflowWire)
        appendBigEndianUInt32(UInt32.max, to: &overflowWire)
        appendBigEndianUInt32(UInt32.max, to: &overflowWire)
        appendBigEndianUInt64(0, to: &overflowWire)

        var decoder3 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder3.append(overflowWire)) { error in
            XCTAssertEqual(
                error as? PipeProtocolError,
                .invalidFrameDimensions(width: UInt32.max, height: UInt32.max)
            )
        }
    }

    func testRejectsMalformedTelemetryJson() {
        let badJson = Data("{not-valid-json".utf8)
        var wire = Data("QM2M".utf8)
        appendBigEndianUInt32(UInt32(badJson.count), to: &wire)
        wire.append(badJson)

        var decoder = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder.append(wire)) { error in
            guard case .invalidTelemetryJson = error as? PipeProtocolError else {
                return XCTFail("Expected invalidTelemetryJson, got \(error)")
            }
        }
    }

    func testDecodesAndEncodesExactBigEndianWireBytesForH264Frame() throws {
        // Exact QM2H wire layout:
        // [0..4]   magic "QM2H" (0x51 0x4D 0x32 0x48)
        // [4..8]   payload_len (UInt32 BE) = 36 + annexB.count
        // Subheader (36 bytes):
        // [0..8]   sequence (UInt64 BE)
        // [8..12]  width (UInt32 BE)
        // [12..16] height (UInt32 BE)
        // [16..20] flags (UInt32 BE, bit 0 = isKeyframe)
        // [20..28] captureUs (UInt64 BE)
        // [28..36] encodeUs (UInt64 BE)
        // [36..]   annexBData
        let annexB = Data([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x01, 0x65, 0x88])
        var expectedWire = Data([0x51, 0x4D, 0x32, 0x48])
        appendBigEndianUInt32(UInt32(36 + annexB.count), to: &expectedWire)
        appendBigEndianUInt64(99, to: &expectedWire)
        appendBigEndianUInt32(1920, to: &expectedWire)
        appendBigEndianUInt32(1080, to: &expectedWire)
        appendBigEndianUInt32(0x0000_0001, to: &expectedWire)
        appendBigEndianUInt64(1_234_567, to: &expectedWire)
        appendBigEndianUInt64(2_345_678, to: &expectedWire)
        expectedWire.append(annexB)

        let packet = H264FramePacket(
            sequence: 99,
            width: 1920,
            height: 1080,
            isKeyframe: true,
            captureUs: 1_234_567,
            encodeUs: 2_345_678,
            annexBData: annexB
        )

        let encodedDirect = try PipeMessageEncoder.encodeH264Frame(packet)
        let encodedViaEnum = try PipeMessageEncoder.encode(.h264Frame(packet))
        XCTAssertEqual(encodedDirect, expectedWire)
        XCTAssertEqual(encodedViaEnum, expectedWire)

        var decoder = PipeFrameDecoder()
        let messages = try decoder.append(expectedWire)
        XCTAssertEqual(decoder.bufferedByteCount, 0)
        XCTAssertEqual(messages, [.h264Frame(packet)])
    }

    func testH264FrameStreamingHandlesChunkedInputAndNonKeyframeFlag() throws {
        let keyframe = H264FramePacket(
            sequence: 1,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 100,
            encodeUs: 250,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x65, 0xAA, 0xBB])
        )
        let delta = H264FramePacket(
            sequence: 2,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 16_766,
            encodeUs: 16_900,
            annexBData: Data([0x00, 0x00, 0x01, 0x41, 0xCC])
        )
        let rawFrame = VideoFramePacket(
            sequence: 3,
            width: 1,
            height: 1,
            captureToDecodeUs: 400,
            bgraData: Data([1, 2, 3, 255])
        )

        var stream = Data()
        stream.append(try PipeMessageEncoder.encodeH264Frame(keyframe))
        stream.append(try PipeMessageEncoder.encode(.h264Frame(delta)))
        stream.append(try PipeMessageEncoder.encode(.frame(rawFrame)))
        stream.append(try PipeMessageEncoder.encode(.endOfStream))

        // Byte-by-byte streaming
        var byteDecoder = PipeFrameDecoder()
        var decodedBytes: [PipeMessage] = []
        for byte in stream {
            decodedBytes.append(contentsOf: try byteDecoder.append(Data([byte])))
        }
        XCTAssertEqual(decodedBytes, [.h264Frame(keyframe), .h264Frame(delta), .frame(rawFrame), .endOfStream])
        XCTAssertEqual(byteDecoder.bufferedByteCount, 0)

        // Prime-sized chunks (11 bytes)
        var chunkDecoder = PipeFrameDecoder()
        var decodedChunks: [PipeMessage] = []
        var offset = 0
        while offset < stream.count {
            let end = min(offset + 11, stream.count)
            decodedChunks.append(contentsOf: try chunkDecoder.append(stream.subdata(in: offset..<end)))
            offset = end
        }
        XCTAssertEqual(decodedChunks, [.h264Frame(keyframe), .h264Frame(delta), .frame(rawFrame), .endOfStream])
        XCTAssertEqual(chunkDecoder.bufferedByteCount, 0)
    }

    func testRejectsInvalidH264FrameHeaderAndPayloadConstraints() {
        XCTAssertEqual(PipeProtocolConstants.h264FrameMagic, "QM2H")
        XCTAssertEqual(PipeProtocolConstants.h264HeaderByteCount, 36)
        XCTAssertEqual(PipeProtocolConstants.maxH264PayloadBytes, 16 * 1024 * 1024)

        // 1. Oversized payload rejected immediately on outer 8-byte header
        var oversizedHeader = Data("QM2H".utf8)
        appendBigEndianUInt32(PipeProtocolConstants.maxH264PayloadBytes + 1, to: &oversizedHeader)
        var decoder1 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder1.append(oversizedHeader)) { error in
            XCTAssertEqual(
                error as? PipeProtocolError,
                .payloadTooLarge(
                    magic: "QM2H",
                    length: PipeProtocolConstants.maxH264PayloadBytes + 1,
                    limit: PipeProtocolConstants.maxH264PayloadBytes
                )
            )
        }

        // 2. Payload shorter than 36-byte H.264 subheader
        var shortHeader = Data("QM2H".utf8)
        appendBigEndianUInt32(35, to: &shortHeader)
        var decoder2 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder2.append(shortHeader)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .h264HeaderTooShort(length: 35))
        }

        // 3. Payload with 36-byte subheader but zero Annex-B bytes
        var emptyPayloadHeader = Data("QM2H".utf8)
        appendBigEndianUInt32(36, to: &emptyPayloadHeader)
        var decoder3 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder3.append(emptyPayloadHeader)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .emptyH264Payload)
        }

        // 4. Zero width / zero height rejected on decode
        var zeroWidthWire = Data("QM2H".utf8)
        appendBigEndianUInt32(37, to: &zeroWidthWire)
        appendBigEndianUInt64(1, to: &zeroWidthWire)
        appendBigEndianUInt32(0, to: &zeroWidthWire)
        appendBigEndianUInt32(64, to: &zeroWidthWire)
        appendBigEndianUInt32(1, to: &zeroWidthWire)
        appendBigEndianUInt64(0, to: &zeroWidthWire)
        appendBigEndianUInt64(0, to: &zeroWidthWire)
        zeroWidthWire.append(0x65)
        var decoder4 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder4.append(zeroWidthWire)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidFrameDimensions(width: 0, height: 64))
        }

        var zeroHeightWire = Data("QM2H".utf8)
        appendBigEndianUInt32(37, to: &zeroHeightWire)
        appendBigEndianUInt64(1, to: &zeroHeightWire)
        appendBigEndianUInt32(64, to: &zeroHeightWire)
        appendBigEndianUInt32(0, to: &zeroHeightWire)
        appendBigEndianUInt32(1, to: &zeroHeightWire)
        appendBigEndianUInt64(0, to: &zeroHeightWire)
        appendBigEndianUInt64(0, to: &zeroHeightWire)
        zeroHeightWire.append(0x65)
        var decoder5 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder5.append(zeroHeightWire)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidFrameDimensions(width: 64, height: 0))
        }

        // 5. Encoder rejects zero dimensions and empty Annex-B payload
        let badDims = H264FramePacket(
            sequence: 1,
            width: 0,
            height: 64,
            isKeyframe: true,
            captureUs: 0,
            encodeUs: 0,
            annexBData: Data([0x00, 0x00, 0x01, 0x65])
        )
        XCTAssertThrowsError(try PipeMessageEncoder.encodeH264Frame(badDims)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidFrameDimensions(width: 0, height: 64))
        }

        let emptyAnnexB = H264FramePacket(
            sequence: 1,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 0,
            encodeUs: 0,
            annexBData: Data()
        )
        XCTAssertThrowsError(try PipeMessageEncoder.encodeH264Frame(emptyAnnexB)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .emptyH264Payload)
        }
    }

    func testAppendUnsafeRawBufferPointerMatchesAppendDataForH264AndTelemetry() throws {
        let keyframe = H264FramePacket(
            sequence: 42,
            width: 1920,
            height: 1080,
            isKeyframe: true,
            captureUs: 10_000,
            encodeUs: 12_500,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x01, 0x65, 0x88, 0x99])
        )
        let telemetry = TelemetrySnapshot(
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: "H.264",
            decoderBackend: "VideoToolbox",
            hardwareAccelerated: true,
            bitrateKbps: 12_500.0,
            networkPath: "LAN",
            rttMs: 1.4,
            statusText: "Streaming"
        )
        let delta = H264FramePacket(
            sequence: 43,
            width: 1920,
            height: 1080,
            isKeyframe: false,
            captureUs: 26_666,
            encodeUs: 28_000,
            annexBData: Data([0x00, 0x00, 0x01, 0x41, 0xAA, 0xBB, 0xCC])
        )

        var stream = Data()
        stream.append(try PipeMessageEncoder.encode(.h264Frame(keyframe)))
        stream.append(try PipeMessageEncoder.encode(.telemetry(telemetry)))
        stream.append(try PipeMessageEncoder.encode(.h264Frame(delta)))
        stream.append(try PipeMessageEncoder.encode(.endOfStream))

        // Decode with Data API as reference.
        var dataDecoder = PipeFrameDecoder()
        let expectedMessages = try dataDecoder.append(stream)
        XCTAssertEqual(dataDecoder.bufferedByteCount, 0)
        XCTAssertEqual(
            expectedMessages,
            [.h264Frame(keyframe), .telemetry(telemetry), .h264Frame(delta), .endOfStream]
        )

        // Decode full stream in one UnsafeRawBufferPointer call (plus empty buffer check).
        var rawWholeDecoder = PipeFrameDecoder()
        let emptyMessages = try rawWholeDecoder.append(UnsafeRawBufferPointer(start: nil, count: 0))
        XCTAssertTrue(emptyMessages.isEmpty)

        let rawWholeMessages: [PipeMessage] = try stream.withUnsafeBytes { rawBuf in
            try rawWholeDecoder.append(rawBuf)
        }
        XCTAssertEqual(rawWholeMessages, expectedMessages)
        XCTAssertEqual(rawWholeDecoder.bufferedByteCount, 0)

        // Decode in irregular chunks via UnsafeRawBufferPointer slices (matching Darwin.read behavior).
        let bytes = [UInt8](stream)
        var rawChunkDecoder = PipeFrameDecoder()
        var chunkMessages: [PipeMessage] = []
        var offset = 0
        try bytes.withUnsafeBytes { fullBuf in
            while offset < bytes.count {
                let chunkLen = min(13, bytes.count - offset)
                let slice = UnsafeRawBufferPointer(
                    start: fullBuf.baseAddress?.advanced(by: offset),
                    count: chunkLen
                )
                chunkMessages.append(contentsOf: try rawChunkDecoder.append(slice))
                offset += chunkLen
            }
        }
        XCTAssertEqual(chunkMessages, expectedMessages)
        XCTAssertEqual(rawChunkDecoder.bufferedByteCount, 0)
    }

    func testQM2HHevcFlagRoundTripAt5120x1440() throws {
        let hevcKey = H264FramePacket(
            sequence: 7,
            width: 5120,
            height: 1440,
            isKeyframe: true,
            captureUs: 320,
            encodeUs: 4_100,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x00, 0x00, 0x00, 0x01, 0x26, 0x01]),
            isHevc: true
        )
        let hevcDelta = H264FramePacket(
            sequence: 8,
            width: 5120,
            height: 1440,
            isKeyframe: false,
            captureUs: 290,
            encodeUs: 3_400,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xAA]),
            isHevc: true
        )

        let encodedKey = try PipeMessageEncoder.encode(.h264Frame(hevcKey))
        let encodedDelta = try PipeMessageEncoder.encode(.h264Frame(hevcDelta))

        // Verify big-endian flags word at offset 24..28 carries 0x03 (keyframe | hevc) and 0x02 (hevc).
        XCTAssertEqual(encodedKey[27], 0x03)
        XCTAssertEqual(encodedDelta[27], 0x02)

        var decoder = PipeFrameDecoder()
        let decoded = try decoder.append(encodedKey + encodedDelta)
        XCTAssertEqual(decoded, [.h264Frame(hevcKey), .h264Frame(hevcDelta)])
    }

    func testDecodesAndEncodesExactBigEndianWireBytesForAudioPacket() throws {
        // Exact QM2A wire layout:
        // [0..4]   magic "QM2A" (0x51 0x4D 0x32 0x41)
        // [4..8]   payload_len (UInt32 BE, 1..=4096) — raw Opus packet byte count only
        // [8..16]  sequence (UInt64 BE)
        // [16..20] sample_rate_hz (UInt32 BE, 8000..=192000)
        // [20..21] channels (UInt8, 1..=8)
        // [21..22] codec (UInt8, 1 = Opus)
        // [22..24] reserved (UInt16 BE, 0)
        // [24..24+payload_len] raw Opus packet bytes
        let opusPayload = Data([0xFC, 0xB0, 0x2E, 0xC3, 0x08, 0x07, 0xA1, 0x0A, 0xEE])
        var expectedWire = Data([0x51, 0x4D, 0x32, 0x41])
        appendBigEndianUInt32(UInt32(opusPayload.count), to: &expectedWire)
        appendBigEndianUInt64(42, to: &expectedWire)
        appendBigEndianUInt32(48_000, to: &expectedWire)
        expectedWire.append(2) // channels
        expectedWire.append(1) // codec = Opus
        expectedWire.append(contentsOf: [0x00, 0x00]) // reserved
        expectedWire.append(opusPayload)

        XCTAssertEqual(expectedWire.count, 24 + opusPayload.count)

        let packet = AudioPacket(
            sequence: 42,
            sampleRateHz: 48_000,
            channels: 2,
            codec: 1,
            payload: opusPayload
        )

        let encodedDirect = try PipeMessageEncoder.encodeAudio(packet)
        let encodedViaEnum = try PipeMessageEncoder.encode(.audio(packet))
        XCTAssertEqual(encodedDirect, expectedWire)
        XCTAssertEqual(encodedViaEnum, expectedWire)

        var decoder = PipeFrameDecoder()
        let messages = try decoder.append(expectedWire)
        XCTAssertEqual(decoder.bufferedByteCount, 0)
        XCTAssertEqual(messages, [.audio(packet)])
    }

    func testAudioPacketsInterleavedWithH264TelemetryAndPartialChunks() throws {
        let h264 = H264FramePacket(
            sequence: 1,
            width: 1280,
            height: 720,
            isKeyframe: true,
            captureUs: 1000,
            encodeUs: 1500,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x65, 0x88])
        )
        let audio1 = AudioPacket(
            sequence: 10,
            sampleRateHz: 48_000,
            channels: 2,
            codec: PipeProtocolConstants.audioCodecOpus,
            payload: Data([0xFC, 0x01, 0x02, 0x03, 0x04])
        )
        let telemetry = TelemetrySnapshot(
            width: 1280,
            height: 720,
            fps: 60.0,
            codec: "H.264",
            statusText: "Streaming"
        )
        let audio2 = AudioPacket(
            sequence: 11,
            sampleRateHz: 24_000,
            channels: 1,
            codec: PipeProtocolConstants.audioCodecOpus,
            payload: Data(repeating: 0xAB, count: 120)
        )

        var stream = Data()
        stream.append(try PipeMessageEncoder.encode(.h264Frame(h264)))
        stream.append(try PipeMessageEncoder.encode(.audio(audio1)))
        stream.append(try PipeMessageEncoder.encode(.telemetry(telemetry)))
        stream.append(try PipeMessageEncoder.encode(.audio(audio2)))
        stream.append(try PipeMessageEncoder.encode(.endOfStream))

        let expected: [PipeMessage] = [
            .h264Frame(h264),
            .audio(audio1),
            .telemetry(telemetry),
            .audio(audio2),
            .endOfStream,
        ]

        // 1-byte-at-a-time streaming splits inside the 24-byte QM2A header and mid-payload.
        var byteDecoder = PipeFrameDecoder()
        var decodedBytes: [PipeMessage] = []
        for byte in stream {
            decodedBytes.append(contentsOf: try byteDecoder.append(Data([byte])))
        }
        XCTAssertEqual(decodedBytes, expected)
        XCTAssertEqual(byteDecoder.bufferedByteCount, 0)

        // Prime-sized chunks (13 bytes) via UnsafeRawBufferPointer.
        var rawDecoder = PipeFrameDecoder()
        var decodedRaw: [PipeMessage] = []
        let bytes = [UInt8](stream)
        var offset = 0
        try bytes.withUnsafeBytes { fullBuf in
            while offset < bytes.count {
                let len = min(13, bytes.count - offset)
                let slice = UnsafeRawBufferPointer(start: fullBuf.baseAddress?.advanced(by: offset), count: len)
                decodedRaw.append(contentsOf: try rawDecoder.append(slice))
                offset += len
            }
        }
        XCTAssertEqual(decodedRaw, expected)
        XCTAssertEqual(rawDecoder.bufferedByteCount, 0)

        // Truncated QM2A packet at EOF leaves bytes buffered cleanly without emitting corrupt packets.
        let truncated = try PipeMessageEncoder.encodeAudio(audio2).prefix(20)
        var eofDecoder = PipeFrameDecoder()
        let partialMessages = try eofDecoder.append(Data(truncated))
        XCTAssertTrue(partialMessages.isEmpty)
        XCTAssertEqual(eofDecoder.bufferedByteCount, 20)
    }

    func testRejectsInvalidAudioPacketBoundsAndAcceptsBoundaryValues() throws {
        XCTAssertEqual(PipeProtocolConstants.audioMagic, "QM2A")
        XCTAssertEqual(PipeProtocolConstants.audioHeaderByteCount, 24)
        XCTAssertEqual(PipeProtocolConstants.maxAudioPayloadBytes, 4096)

        // 1. Empty payload (payload_len == 0) rejected immediately on 8-byte header
        var emptyHeader = Data("QM2A".utf8)
        appendBigEndianUInt32(0, to: &emptyHeader)
        var decoder1 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder1.append(emptyHeader)) { error in
            XCTAssertEqual(error as? PipeProtocolError, .emptyAudioPayload)
        }

        // 2. Oversized payload (payload_len == 4097) rejected immediately on 8-byte header
        var oversizedHeader = Data("QM2A".utf8)
        appendBigEndianUInt32(4097, to: &oversizedHeader)
        var decoder2 = PipeFrameDecoder()
        XCTAssertThrowsError(try decoder2.append(oversizedHeader)) { error in
            XCTAssertEqual(
                error as? PipeProtocolError,
                .payloadTooLarge(magic: "QM2A", length: 4097, limit: 4096)
            )
        }

        // 3. Invalid sample rates (below 8000 and above 192000) rejected on 24-byte header
        for badRate: UInt32 in [0, 7_999, 192_001] {
            var badRateWire = Data("QM2A".utf8)
            appendBigEndianUInt32(4, to: &badRateWire)
            appendBigEndianUInt64(1, to: &badRateWire)
            appendBigEndianUInt32(badRate, to: &badRateWire)
            badRateWire.append(2) // channels
            badRateWire.append(1) // codec
            badRateWire.append(contentsOf: [0, 0]) // reserved
            var d = PipeFrameDecoder()
            XCTAssertThrowsError(try d.append(badRateWire)) { error in
                XCTAssertEqual(error as? PipeProtocolError, .invalidAudioSampleRate(badRate))
            }
        }

        // 4. Invalid channel counts (0 and 9) rejected on 24-byte header
        for badChannels: UInt8 in [0, 9, 255] {
            var badChWire = Data("QM2A".utf8)
            appendBigEndianUInt32(4, to: &badChWire)
            appendBigEndianUInt64(1, to: &badChWire)
            appendBigEndianUInt32(48_000, to: &badChWire)
            badChWire.append(badChannels)
            badChWire.append(1) // codec
            badChWire.append(contentsOf: [0, 0]) // reserved
            var d = PipeFrameDecoder()
            XCTAssertThrowsError(try d.append(badChWire)) { error in
                XCTAssertEqual(error as? PipeProtocolError, .invalidAudioChannelCount(badChannels))
            }
        }

        // 5. Encoder rejects invalid bounds too
        XCTAssertThrowsError(
            try PipeMessageEncoder.encodeAudio(AudioPacket(sequence: 1, sampleRateHz: 48_000, channels: 2, payload: Data()))
        ) { error in
            XCTAssertEqual(error as? PipeProtocolError, .emptyAudioPayload)
        }
        XCTAssertThrowsError(
            try PipeMessageEncoder.encodeAudio(AudioPacket(sequence: 1, sampleRateHz: 48_000, channels: 2, payload: Data(repeating: 1, count: 4097)))
        ) { error in
            XCTAssertEqual(error as? PipeProtocolError, .payloadTooLarge(magic: "QM2A", length: 4097, limit: 4096))
        }
        XCTAssertThrowsError(
            try PipeMessageEncoder.encodeAudio(AudioPacket(sequence: 1, sampleRateHz: 4_000, channels: 2, payload: Data([0xFC])))
        ) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidAudioSampleRate(4_000))
        }
        XCTAssertThrowsError(
            try PipeMessageEncoder.encodeAudio(AudioPacket(sequence: 1, sampleRateHz: 48_000, channels: 0, payload: Data([0xFC])))
        ) { error in
            XCTAssertEqual(error as? PipeProtocolError, .invalidAudioChannelCount(0))
        }

        // 6. Boundary valid packets (min/max sampleRateHz, min/max channels, max 4096-byte payload)
        let minBoundary = AudioPacket(sequence: 1, sampleRateHz: 8_000, channels: 1, codec: 1, payload: Data([0xFC]))
        let maxBoundary = AudioPacket(sequence: 2, sampleRateHz: 192_000, channels: 8, codec: 1, payload: Data(repeating: 0x55, count: 4096))
        var boundaryDecoder = PipeFrameDecoder()
        let encoded = try PipeMessageEncoder.encodeAudio(minBoundary) + PipeMessageEncoder.encodeAudio(maxBoundary)
        let decoded = try boundaryDecoder.append(encoded)
        XCTAssertEqual(decoded, [.audio(minBoundary), .audio(maxBoundary)])
    }
}
