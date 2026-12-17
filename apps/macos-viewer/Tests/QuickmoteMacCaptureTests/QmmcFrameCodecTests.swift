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
}
