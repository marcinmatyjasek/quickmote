import Foundation
import XCTest
@testable import QuickmoteMacCaptureCore

final class QmmcFrameCodecTests: XCTestCase {
    func testEncodesAndDecodesBigEndianQmmcHeaderAndPayload() throws {
        let width: UInt32 = 4
        let height: UInt32 = 2
        let payload = Data((0..<Int(width * height * 4)).map { UInt8($0 & 0xFF) })

        let packet = QmmcFramePacket(
            sequence: 42,
            width: width,
            height: height,
            pixelFormat: .bgra8,
            captureStartUs: 1_000_250,
            captureDoneUs: 1_003_750,
            payload: payload
        )

        let encoded = try QmmcFrameCodec.encode(packet)
        XCTAssertEqual(encoded.count, 41 + payload.count)
        XCTAssertEqual(Array(encoded.prefix(4)), [0x51, 0x4D, 0x4D, 0x43]) // "QMMC"
        // Verify big-endian sequence at bytes 4..12
        XCTAssertEqual(Array(encoded[4..<12]), [0, 0, 0, 0, 0, 0, 0, 42])
        // Verify pixel_format byte at offset 20 (0 = Bgra8)
        XCTAssertEqual(encoded[20], 0)
        // Verify payload_len at bytes 37..41 (BE = 32)
        XCTAssertEqual(Array(encoded[37..<41]), [0, 0, 0, 32])

        let decoded = try QmmcFrameCodec.decode(encoded)
        XCTAssertEqual(decoded.consumed, encoded.count)
        XCTAssertEqual(decoded.packet, packet)
    }

    func testEncodesNv12FormatByteAsOne() throws {
        let width: UInt32 = 4
        let height: UInt32 = 4
        let payload = Data(repeating: 0x80, count: 24) // 4*4 + 4*2

        let packet = QmmcFramePacket(
            sequence: 0,
            width: width,
            height: height,
            pixelFormat: .nv12,
            captureStartUs: 100,
            captureDoneUs: 200,
            payload: payload
        )

        let encoded = try QmmcFrameCodec.encode(packet)
        XCTAssertEqual(encoded[20], 1)

        let decoded = try QmmcFrameCodec.decode(encoded)
        XCTAssertEqual(decoded.packet, packet)
    }

    func testRejectsMismatchedPayloadLengthOnEncodeAndBadMagicOnDecode() {
        let badPacket = QmmcFramePacket(
            sequence: 0,
            width: 4,
            height: 4,
            pixelFormat: .nv12,
            captureStartUs: 0,
            captureDoneUs: 1,
            payload: Data(repeating: 0, count: 10)
        )
        XCTAssertThrowsError(try QmmcFrameCodec.encode(badPacket))

        var badMagic = Data(repeating: 0, count: 41)
        badMagic[0] = 0x58
        XCTAssertThrowsError(try QmmcFrameCodec.decode(badMagic))
    }

    func testFormatsReadyAndErrorControlLines() {
        let ready = QmmcFrameCodec.formatReadyLine(
            width: 2560,
            height: 1440,
            fps: 60,
            pixelFormat: .nv12,
            displayId: 1,
            displays: 2,
            scale: 2.0
        )
        XCTAssertEqual(
            ready,
            "READY width=2560 height=1440 fps=60 pixel_format=nv12 display_id=1 displays=2 scale=2.0"
        )

        let errorLine = QmmcFrameCodec.formatErrorLine(
            code: .permissionDenied,
            detail: "Screen Recording\npermission denied"
        )
        XCTAssertEqual(
            errorLine,
            "ERROR code=permission_denied detail=Screen Recording permission denied"
        )
    }

    func testEncodesAndDecodesLittleEndianQmehPackets() throws {
        let payload = Data([0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0xFE])
        let packet = QmehFramePacket(
            isKeyframe: true,
            isHevc: true,
            captureUs: 0x0102_0304_0506_0708,
            encodeUs: 2_500,
            payload: payload
        )

        let encoded = try QmehFrameCodec.encode(packet)
        XCTAssertEqual(encoded.count, 28 + payload.count)
        // Magic "QMEH"
        XCTAssertEqual(Array(encoded[0..<4]), [0x51, 0x4D, 0x45, 0x48])
        // Flags LE: 0x01 (KEYFRAME) | 0x02 (HEVC) = 0x03
        XCTAssertEqual(Array(encoded[4..<8]), [0x03, 0x00, 0x00, 0x00])
        // capture_us LE
        XCTAssertEqual(
            Array(encoded[8..<16]),
            [0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]
        )
        // encode_us LE (2500 = 0x09C4)
        XCTAssertEqual(
            Array(encoded[16..<24]),
            [0xC4, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]
        )
        // payload_len LE (8)
        XCTAssertEqual(Array(encoded[24..<28]), [0x08, 0x00, 0x00, 0x00])
        XCTAssertEqual(Data(encoded[28...]), payload)

        let decoded = try QmehFrameCodec.decode(encoded)
        XCTAssertEqual(decoded.consumed, encoded.count)
        XCTAssertEqual(decoded.packet, packet)

        // H.264 delta frame has flags == 0
        let h264Delta = QmehFramePacket(
            isKeyframe: false,
            isHevc: false,
            captureUs: 400,
            encodeUs: 900,
            payload: Data([0x00, 0x00, 0x00, 0x01, 0x41, 0x9A])
        )
        let encodedDelta = try QmehFrameCodec.encode(h264Delta)
        XCTAssertEqual(Array(encodedDelta[4..<8]), [0x00, 0x00, 0x00, 0x00])
        XCTAssertEqual(try QmehFrameCodec.decode(encodedDelta).packet, h264Delta)
    }

    func testQmehRejectsEmptyPayloadAndFormatsReadyEncodedLine() {
        let emptyPacket = QmehFramePacket(
            isKeyframe: true,
            isHevc: true,
            captureUs: 0,
            encodeUs: 0,
            payload: Data()
        )
        XCTAssertThrowsError(try QmehFrameCodec.encode(emptyPacket))

        let readyLine = QmehFrameCodec.formatReadyEncodedLine(
            width: 5120,
            height: 1440,
            fps: 60,
            codec: "hevc",
            displayId: 3,
            displays: 2,
            scale: 2.0,
            hardwareAccelerated: true
        )
        XCTAssertEqual(
            readyLine,
            "READY_ENCODED width=5120 height=1440 fps=60 codec=hevc display_id=3 displays=2 scale=2.0 hw=true"
        )
    }

    func testConvertsLengthPrefixedAvccHvccToAnnexBWithParameterSets() throws {
        let vps = Data([0x40, 0x01, 0x0C])
        let sps = Data([0x42, 0x01, 0x01])
        let pps = Data([0x44, 0x01, 0xC1])
        let slice = Data([0x26, 0x01, 0xAF, 0x00])

        var hvcc = Data()
        var beLen = UInt32(slice.count).bigEndian
        withUnsafeBytes(of: &beLen) { hvcc.append(contentsOf: $0) }
        hvcc.append(slice)

        let annexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            hvcc,
            parameterSets: [vps, sps, pps]
        )

        var expected = Data()
        for nal in [vps, sps, pps, slice] {
            expected.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
            expected.append(nal)
        }
        XCTAssertEqual(annexB, expected)
    }
}
