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
}
