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

    private func makeLengthPrefixed(_ nals: [Data]) -> Data {
        var result = Data()
        for nal in nals {
            var beLen = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &beLen) { result.append(contentsOf: $0) }
            result.append(nal)
        }
        return result
    }

    private func makeAnnexB(_ nals: [Data]) -> Data {
        var result = Data()
        for nal in nals {
            result.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
            result.append(nal)
        }
        return result
    }

    func testConvertsLengthPrefixedAvccHvccToAnnexBWithParameterSets() throws {
        let vps = Data([0x40, 0x01, 0x0C])
        let sps = Data([0x42, 0x01, 0x01])
        let pps = Data([0x44, 0x01, 0xC1])
        let slice = Data([0x26, 0x01, 0xAF, 0x00])

        let hvcc = makeLengthPrefixed([slice])

        let annexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            hvcc,
            parameterSets: [vps, sps, pps],
            isHevc: true
        )

        XCTAssertEqual(annexB, makeAnnexB([vps, sps, pps, slice]))
    }

    func testStripsHevcFillerNalUnitsWhilePreservingSlicesAndParameterSets() throws {
        let vps = Data([0x40, 0x01, 0x0C]) // HEVC type 32
        let sps = Data([0x42, 0x01, 0x01]) // HEVC type 33
        let pps = Data([0x44, 0x01, 0xC1]) // HEVC type 34
        let idr = Data([0x26, 0x01, 0xAF, 0x00]) // HEVC type 19 (IDR_W_RADL)
        let nonIdr = Data([0x02, 0x01, 0xD0, 0x11]) // HEVC type 1 (TRAIL_R)
        let fillerA = Data([0x4C, 0x01, 0xFF, 0xFF, 0x80]) // (0x4C >> 1) & 0x3F == 38 (FD_NUT)
        let fillerB = Data([0x4D, 0x01, 0xFF, 0x80]) // (0x4D >> 1) & 0x3F == 38 (FD_NUT)

        let hvcc = makeLengthPrefixed([fillerA, idr, fillerB, nonIdr])
        let annexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            hvcc,
            parameterSets: [vps, sps, pps],
            isHevc: true
        )

        XCTAssertEqual(annexB, makeAnnexB([vps, sps, pps, idr, nonIdr]))
    }

    func testStripsH264FillerNalUnitsWhilePreservingSlicesAndParameterSets() throws {
        let sps = Data([0x67, 0x64, 0x00, 0x1F]) // H.264 type 7
        let pps = Data([0x68, 0xEB, 0xE3, 0xCB]) // H.264 type 8
        let idr = Data([0x65, 0x88, 0x84, 0x21]) // H.264 type 5
        let nonIdr = Data([0x41, 0x9A, 0x24, 0x00]) // H.264 type 1
        let filler = Data([0x0C, 0xFF, 0xFF, 0xFF, 0x80]) // 0x0C & 0x1F == 12 (filler data)

        let avcc = makeLengthPrefixed([filler, idr, filler, nonIdr])
        let annexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            avcc,
            parameterSets: [sps, pps],
            isHevc: false
        )

        XCTAssertEqual(annexB, makeAnnexB([sps, pps, idr, nonIdr]))
    }

    func testFillerStrippingRespectsCodecNalHeaderLayout() throws {
        // 0x4D has HEVC nal_unit_type == 38 ((0x4D >> 1) & 0x3F == 38),
        // but H.264 nal_unit_type == 13 (0x4D & 0x1F == 13, SPS extension, not filler).
        let h264Type13 = Data([0x4D, 0x01, 0xAA, 0xBB])
        let h264Slice = Data([0x41, 0x9A, 0x01])
        let avcc = makeLengthPrefixed([h264Type13, h264Slice])
        let h264AnnexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            avcc,
            isHevc: false
        )
        XCTAssertEqual(h264AnnexB, makeAnnexB([h264Type13, h264Slice]))

        // 0x0C has H.264 lower 5 bits == 12 (filler),
        // but HEVC nal_unit_type == 6 ((0x0C >> 1) & 0x3F == 6, RADL_N slice, not filler).
        let hevcType6 = Data([0x0C, 0x01, 0xCC, 0xDD])
        let hevcSlice = Data([0x02, 0x01, 0xEE])
        let hvcc = makeLengthPrefixed([hevcType6, hevcSlice])
        let hevcAnnexB = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            hvcc,
            isHevc: true
        )
        XCTAssertEqual(hevcAnnexB, makeAnnexB([hevcType6, hevcSlice]))
    }

    func testFillerOnlySampleReturnsEmptyAnnexBPayload() throws {
        let hevcFillerOnly = makeLengthPrefixed([
            Data([0x4C, 0x01, 0xFF, 0xFF, 0x80]),
            Data([0x4D, 0x01, 0xFF, 0x80]),
        ])
        let hevcResult = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            hevcFillerOnly,
            isHevc: true
        )
        XCTAssertTrue(hevcResult.isEmpty)

        let h264FillerOnly = makeLengthPrefixed([
            Data([0x0C, 0xFF, 0xFF, 0x80]),
        ])
        let h264Result = try QmehFrameCodec.convertLengthPrefixedToAnnexB(
            h264FillerOnly,
            isHevc: false
        )
        XCTAssertTrue(h264Result.isEmpty)
    }
}
