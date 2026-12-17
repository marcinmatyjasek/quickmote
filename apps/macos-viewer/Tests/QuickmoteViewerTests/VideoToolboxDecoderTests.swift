import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox
import XCTest
@testable import QuickmoteViewerCore

final class VideoToolboxDecoderTests: XCTestCase {
    // Valid 64x64 solid-blue H.264 Baseline Annex-B NAL units (no B-frames):
    // SPS (type 7), PPS (type 8), IDR (type 5), and follow-up P-slice (type 1).
    private static let sampleSps: [UInt8] = [
        0x67, 0x42, 0xC0, 0x0A, 0xD9, 0x04, 0x26, 0xC0,
        0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00,
        0x03, 0x01, 0xE2, 0x3C, 0x48, 0x99, 0x20,
    ]
    private static let samplePps: [UInt8] = [
        0x68, 0xCB, 0x83, 0xCB, 0x20,
    ]
    private static let sampleIdr: [UInt8] = [
        0x65, 0x88, 0x84, 0x04, 0xBC, 0x46, 0x28, 0x00,
        0x0C, 0xC4, 0xC7, 0x00, 0x01, 0x7D, 0x68, 0xE0,
        0x00, 0x22, 0x43, 0x27, 0x27, 0x27, 0x5D, 0x75,
        0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x80,
    ]
    private static let samplePSlice: [UInt8] = [
        0x41, 0x9A, 0x38, 0x0A, 0x78, 0x46,
    ]

    private func makeKeyframeAnnexB() -> Data {
        var data = Data()
        data.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        data.append(contentsOf: Self.sampleSps)
        data.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        data.append(contentsOf: Self.samplePps)
        data.append(contentsOf: [0x00, 0x00, 0x01])
        data.append(contentsOf: Self.sampleIdr)
        return data
    }

    private func makePSliceAnnexB() -> Data {
        var data = Data([0x00, 0x00, 0x00, 0x01])
        data.append(contentsOf: Self.samplePSlice)
        return data
    }

    func testAnnexBParserSplitsMixed3ByteAnd4ByteStartCodesAndSkipsEmptySlices() {
        var stream = Data()
        // Leading garbage before first start code should be ignored
        stream.append(contentsOf: [0xDE, 0xAD])
        // 4-byte start code + SPS
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.sampleSps)
        // Consecutive empty start codes should be skipped
        stream.append(contentsOf: [0x00, 0x00, 0x01])
        // 4-byte start code + PPS
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.samplePps)
        // 3-byte start code + IDR
        stream.append(contentsOf: [0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.sampleIdr)
        // 4-byte start code + P-slice
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.samplePSlice)
        // Trailing start code with no payload should be ignored
        stream.append(contentsOf: [0x00, 0x00, 0x01])

        let nals = AnnexBNalParser.parseNalUnits(stream)
        XCTAssertEqual(nals.count, 4)
        XCTAssertEqual(nals[0], Data(Self.sampleSps))
        XCTAssertEqual(nals[1], Data(Self.samplePps))
        XCTAssertEqual(nals[2], Data(Self.sampleIdr))
        XCTAssertEqual(nals[3], Data(Self.samplePSlice))

        XCTAssertEqual(AnnexBNalParser.nalUnitType(nals[0]), 7)
        XCTAssertEqual(AnnexBNalParser.nalUnitType(nals[1]), 8)
        XCTAssertEqual(AnnexBNalParser.nalUnitType(nals[2]), 5)
        XCTAssertEqual(AnnexBNalParser.nalUnitType(nals[3]), 1)
        XCTAssertEqual(AnnexBNalParser.nalUnitType(Data()), 0)

        XCTAssertTrue(AnnexBNalParser.parseNalUnits(Data()).isEmpty)
        XCTAssertTrue(AnnexBNalParser.parseNalUnits(Data([0x01, 0x02, 0x03])).isEmpty)
    }

    func testScanNalSlicesMatchesParseNalUnitsAcrossStartCodesAndEdgeCases() {
        var stream = Data()
        // Leading garbage before first start code
        stream.append(contentsOf: [0xDE, 0xAD])
        // 4-byte start code + AUD (type 9)
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x09, 0x10])
        // Extra leading zero before 4-byte start code (00 00 00 00 01) + SPS (contains 00 00 03)
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.sampleSps)
        // Consecutive empty start codes
        stream.append(contentsOf: [0x00, 0x00, 0x01])
        // 3-byte start code + SEI (type 6)
        stream.append(contentsOf: [0x00, 0x00, 0x01, 0x06, 0x05, 0x02, 0xAA, 0xBB, 0x80])
        // 4-byte start code + PPS
        stream.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.samplePps)
        // 3-byte start code + IDR
        stream.append(contentsOf: [0x00, 0x00, 0x01])
        stream.append(contentsOf: Self.sampleIdr)
        // Trailing start code with no payload
        stream.append(contentsOf: [0x00, 0x00, 0x01])

        let expectedNals = AnnexBNalParser.parseNalUnits(stream)
        let slices = AnnexBNalParser.scanNalSlices(stream)

        XCTAssertEqual(slices.count, expectedNals.count)
        for (slice, expectedNal) in zip(slices, expectedNals) {
            let slicedData = stream.subdata(in: slice.offset..<(slice.offset + slice.length))
            XCTAssertEqual(slicedData, expectedNal)
            XCTAssertEqual(slice.nalType, AnnexBNalParser.nalUnitType(expectedNal))
        }

        XCTAssertTrue(AnnexBNalParser.scanNalSlices(Data()).isEmpty)
        XCTAssertTrue(AnnexBNalParser.scanNalSlices(Data([0x01, 0x02, 0x03])).isEmpty)
    }

    func testBuildAvccSampleDataPrefixesEachNalWith4ByteBigEndianLength() {
        let nal1 = Data([0x65, 0x11, 0x22])
        let nal2 = Data([0x41, 0x33])
        let avcc = AnnexBNalParser.buildAvccSampleData(from: [nal1, Data(), nal2])

        let expected = Data([
            0x00, 0x00, 0x00, 0x03, 0x65, 0x11, 0x22,
            0x00, 0x00, 0x00, 0x02, 0x41, 0x33,
        ])
        XCTAssertEqual(avcc, expected)
    }

    func testVideoToolboxDecoderDecodesRealH264KeyframeAndFollowUpPSliceIntoCGImage() throws {
        let decoder = VideoToolboxH264Decoder()
        defer { decoder.invalidate() }

        // 1. P-slice before any IDR must be skipped cleanly (returns nil)
        let earlyPFrame = H264FramePacket(
            sequence: 1,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 1_000,
            encodeUs: 1_200,
            annexBData: makePSliceAnnexB()
        )
        XCTAssertNil(try decoder.decode(earlyPFrame))

        // 2. SPS + PPS + IDR must decode via Apple VideoToolbox into a real 64x64 CGImage
        let keyframe = H264FramePacket(
            sequence: 2,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 17_667,
            encodeUs: 17_900,
            annexBData: makeKeyframeAnnexB()
        )
        let decodedIdr = try XCTUnwrap(try decoder.decode(keyframe))
        XCTAssertEqual(decodedIdr.sequence, 2)
        XCTAssertEqual(decodedIdr.width, 64)
        XCTAssertEqual(decodedIdr.height, 64)
        XCTAssertEqual(decodedIdr.image.width, 64)
        XCTAssertEqual(decodedIdr.image.height, 64)
        XCTAssertGreaterThanOrEqual(decodedIdr.decodeDurationUs, 1)

        // Verify decoded center pixel is genuinely blue (R low, G low, B high)
        let centerRgba = try sampleCenterPixelRGBA(from: decodedIdr.image)
        XCTAssertLessThan(centerRgba.r, 40)
        XCTAssertLessThan(centerRgba.g, 40)
        XCTAssertGreaterThan(centerRgba.b, 200)

        // 3. Follow-up P-slice without SPS/PPS must decode using the active session
        let deltaFrame = H264FramePacket(
            sequence: 3,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 34_333,
            encodeUs: 34_500,
            annexBData: makePSliceAnnexB()
        )
        let decodedDelta = try XCTUnwrap(try decoder.decode(deltaFrame))
        XCTAssertEqual(decodedDelta.sequence, 3)
        XCTAssertEqual(decodedDelta.width, 64)
        XCTAssertEqual(decodedDelta.height, 64)
        XCTAssertEqual(decodedDelta.image.width, 64)
        XCTAssertEqual(decodedDelta.image.height, 64)

        // 4. After invalidate(), decoder waits for a keyframe again and recovers on next IDR
        decoder.invalidate()
        XCTAssertNil(try decoder.decode(deltaFrame))

        let recoveryIdr = H264FramePacket(
            sequence: 4,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 51_000,
            encodeUs: 51_200,
            annexBData: makeKeyframeAnnexB()
        )
        let decodedRecovery = try XCTUnwrap(try decoder.decode(recoveryIdr))
        XCTAssertEqual(decodedRecovery.sequence, 4)
        XCTAssertEqual(decodedRecovery.image.width, 64)
        XCTAssertEqual(decodedRecovery.image.height, 64)
    }

    func testVideoToolboxDecoderDecodeSurfaceReturnsIOSurfaceBackedPixelBufferForIdrAndPFrame() throws {
        let decoder = VideoToolboxH264Decoder()
        defer { decoder.invalidate() }

        let earlyPFrame = H264FramePacket(
            sequence: 10,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 1_000,
            encodeUs: 1_200,
            annexBData: makePSliceAnnexB()
        )
        XCTAssertNil(try decoder.decodeSurface(earlyPFrame))

        let keyframe = H264FramePacket(
            sequence: 11,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 17_667,
            encodeUs: 17_900,
            annexBData: makeKeyframeAnnexB()
        )
        let idrSurface = try XCTUnwrap(try decoder.decodeSurface(keyframe))
        XCTAssertEqual(idrSurface.sequence, 11)
        XCTAssertEqual(idrSurface.width, 64)
        XCTAssertEqual(idrSurface.height, 64)
        XCTAssertEqual(CVPixelBufferGetWidth(idrSurface.pixelBuffer), 64)
        XCTAssertEqual(CVPixelBufferGetHeight(idrSurface.pixelBuffer), 64)
        XCTAssertEqual(
            CVPixelBufferGetPixelFormatType(idrSurface.pixelBuffer),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        )
        XCTAssertNotNil(idrSurface.ioSurfaceObject)
        XCTAssertGreaterThanOrEqual(idrSurface.decodeDurationUs, 1)

        // Lazy CGImage fallback should also produce the expected solid-blue 64x64 frame.
        let fallbackImage = try XCTUnwrap(idrSurface.makeCGImage())
        XCTAssertEqual(fallbackImage.width, 64)
        XCTAssertEqual(fallbackImage.height, 64)
        let centerRgba = try sampleCenterPixelRGBA(from: fallbackImage)
        XCTAssertLessThan(centerRgba.r, 40)
        XCTAssertLessThan(centerRgba.g, 40)
        XCTAssertGreaterThan(centerRgba.b, 200)

        let deltaFrame = H264FramePacket(
            sequence: 12,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 34_333,
            encodeUs: 34_500,
            annexBData: makePSliceAnnexB()
        )
        let deltaSurface = try XCTUnwrap(try decoder.decodeSurface(deltaFrame))
        XCTAssertEqual(deltaSurface.sequence, 12)
        XCTAssertEqual(deltaSurface.width, 64)
        XCTAssertEqual(deltaSurface.height, 64)
        XCTAssertEqual(
            CVPixelBufferGetPixelFormatType(deltaSurface.pixelBuffer),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        )
        XCTAssertNotNil(deltaSurface.ioSurfaceObject)
        XCTAssertGreaterThanOrEqual(deltaSurface.decodeDurationUs, 1)
    }

    func testDecodeSurfaceHandlesMultiNalFramesWithAudSeiMixedStartCodesAndRepeatedParameterSets() throws {
        let decoder = VideoToolboxH264Decoder()
        defer { decoder.invalidate() }

        // Build an Annex-B keyframe containing AUD (type 9), SEI (type 6), SPS (type 7),
        // PPS (type 8), and IDR (type 5) with mixed 3-byte and 4-byte start codes.
        var richKeyframeAnnexB = Data()
        richKeyframeAnnexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x09, 0x10]) // AUD
        richKeyframeAnnexB.append(contentsOf: [0x00, 0x00, 0x01, 0x06, 0x05, 0x01, 0xFF, 0x80]) // SEI
        richKeyframeAnnexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        richKeyframeAnnexB.append(contentsOf: Self.sampleSps)
        richKeyframeAnnexB.append(contentsOf: [0x00, 0x00, 0x01])
        richKeyframeAnnexB.append(contentsOf: Self.samplePps)
        richKeyframeAnnexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        richKeyframeAnnexB.append(contentsOf: Self.sampleIdr)

        let idrPacket1 = H264FramePacket(
            sequence: 20,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 1_000,
            encodeUs: 1_200,
            annexBData: richKeyframeAnnexB
        )
        let surface1 = try XCTUnwrap(try decoder.decodeSurface(idrPacket1))
        XCTAssertEqual(
            CVPixelBufferGetPixelFormatType(surface1.pixelBuffer),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        )
        XCTAssertNotNil(surface1.ioSurfaceObject)
        let image1 = try XCTUnwrap(surface1.makeCGImage())
        let rgba1 = try sampleCenterPixelRGBA(from: image1)
        XCTAssertLessThan(rgba1.r, 40)
        XCTAssertLessThan(rgba1.g, 40)
        XCTAssertGreaterThan(rgba1.b, 200)

        // Second IDR with identical SPS/PPS should reuse cached parameter sets without copying
        // or rebuilding the decompression session.
        let idrPacket2 = H264FramePacket(
            sequence: 21,
            width: 64,
            height: 64,
            isKeyframe: true,
            captureUs: 17_667,
            encodeUs: 17_900,
            annexBData: richKeyframeAnnexB
        )
        let surface2 = try XCTUnwrap(try decoder.decodeSurface(idrPacket2))
        XCTAssertEqual(surface2.sequence, 21)
        XCTAssertEqual(
            CVPixelBufferGetPixelFormatType(surface2.pixelBuffer),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        )
        XCTAssertNotNil(surface2.ioSurfaceObject)

        // Follow-up P-frame prefixed with AUD + SEI and using a 3-byte start code for the P-slice.
        var richPFrameAnnexB = Data()
        richPFrameAnnexB.append(contentsOf: [0x00, 0x00, 0x01, 0x09, 0x30]) // AUD
        richPFrameAnnexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x06, 0x00, 0x80]) // SEI
        richPFrameAnnexB.append(contentsOf: [0x00, 0x00, 0x01])
        richPFrameAnnexB.append(contentsOf: Self.samplePSlice)

        let pPacket = H264FramePacket(
            sequence: 22,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 34_333,
            encodeUs: 34_500,
            annexBData: richPFrameAnnexB
        )
        let surface3 = try XCTUnwrap(try decoder.decodeSurface(pPacket))
        XCTAssertEqual(surface3.sequence, 22)
        XCTAssertEqual(surface3.width, 64)
        XCTAssertEqual(surface3.height, 64)
        XCTAssertEqual(
            CVPixelBufferGetPixelFormatType(surface3.pixelBuffer),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        )
        XCTAssertNotNil(surface3.ioSurfaceObject)
        let image3 = try XCTUnwrap(surface3.makeCGImage())
        let rgba3 = try sampleCenterPixelRGBA(from: image3)
        XCTAssertLessThan(rgba3.r, 40)
        XCTAssertLessThan(rgba3.g, 40)
        XCTAssertGreaterThan(rgba3.b, 200)

        // Non-VCL-only packet (AUD + SEI only) must return nil without error.
        let nonVclOnly = H264FramePacket(
            sequence: 23,
            width: 64,
            height: 64,
            isKeyframe: false,
            captureUs: 51_000,
            encodeUs: 51_200,
            annexBData: Data([0x00, 0x00, 0x00, 0x01, 0x09, 0x10, 0x00, 0x00, 0x01, 0x06, 0x00, 0x80])
        )
        XCTAssertNil(try decoder.decodeSurface(nonVclOnly))
    }

    func testHardwareHevc5120x1440DecodeSurfaceProducesIOSurface() throws {
        let width: Int32 = 5120
        let height: Int32 = 1440
        let annexBPackets = try encodeHevcTestFrames(width: width, height: height, count: 2)
        XCTAssertEqual(annexBPackets.count, 2)

        let decoder = VideoToolboxH264Decoder()
        for (idx, payload) in annexBPackets.enumerated() {
            let packet = H264FramePacket(
                sequence: UInt64(idx),
                width: UInt32(width),
                height: UInt32(height),
                isKeyframe: idx == 0,
                captureUs: 200,
                encodeUs: 4_000,
                annexBData: payload,
                isHevc: true
            )
            let surface = try XCTUnwrap(try decoder.decodeSurface(packet))
            XCTAssertEqual(surface.width, UInt32(width))
            XCTAssertEqual(surface.height, UInt32(height))
            XCTAssertNotNil(surface.ioSurfaceObject)
        }
        XCTAssertTrue(
            decoder.isHardwareAccelerated,
            "5120x1440 HEVC decode should run on Apple Silicon VideoToolbox hardware"
        )

        // Simulate mid-stream recovery: invalidate session while keeping cached VPS/SPS/PPS,
        // verify P-frames are skipped until the next IRAP keyframe, then decode recovers cleanly.
        decoder.resetSessionForRecovery()
        let skippedDelta = H264FramePacket(
            sequence: 10,
            width: UInt32(width),
            height: UInt32(height),
            isKeyframe: false,
            captureUs: 200,
            encodeUs: 4_000,
            annexBData: annexBPackets[1],
            isHevc: true
        )
        XCTAssertNil(try decoder.decodeSurface(skippedDelta))
        let recoveryKey = H264FramePacket(
            sequence: 11,
            width: UInt32(width),
            height: UInt32(height),
            isKeyframe: true,
            captureUs: 200,
            encodeUs: 4_000,
            annexBData: annexBPackets[0],
            isHevc: true
        )
        let recoveredSurface = try XCTUnwrap(try decoder.decodeSurface(recoveryKey))
        XCTAssertEqual(recoveredSurface.width, UInt32(width))
        XCTAssertEqual(recoveredSurface.height, UInt32(height))
        XCTAssertNotNil(recoveredSurface.ioSurfaceObject)
        XCTAssertTrue(decoder.isHardwareAccelerated)
    }

    private func encodeHevcTestFrames(width: Int32, height: Int32, count: Int) throws -> [Data] {
        final class OutputBox: @unchecked Sendable {
            var packets: [Data] = []
        }

        let box = OutputBox()
        var sessionOut: VTCompressionSession?
        let spec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: kCFBooleanTrue as Any,
        ]
        let srcAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferWidthKey: Int(width),
            kCVPixelBufferHeightKey: Int(height),
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any],
        ]
        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: spec as CFDictionary,
            imageBufferAttributes: srcAttrs as CFDictionary,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &sessionOut
        )
        XCTAssertEqual(createStatus, noErr)
        let session = try XCTUnwrap(sessionOut)
        defer { VTCompressionSessionInvalidate(session) }

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: 0 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ConstantBitRate, value: 16_000_000 as CFNumber)
        VTCompressionSessionPrepareToEncodeFrames(session)

        let pool = try XCTUnwrap(VTCompressionSessionGetPixelBufferPool(session))

        for i in 0..<count {
            var pbOut: CVPixelBuffer?
            XCTAssertEqual(CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &pbOut), kCVReturnSuccess)
            let pb = try XCTUnwrap(pbOut)
            CVPixelBufferLockBaseAddress(pb, [])
            if let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0) {
                memset(yBase, Int32(32 + i * 24), CVPixelBufferGetBytesPerRowOfPlane(pb, 0) * Int(height))
            }
            if let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1) {
                memset(uvBase, 128, CVPixelBufferGetBytesPerRowOfPlane(pb, 1) * Int(height / 2))
            }
            CVPixelBufferUnlockBaseAddress(pb, [])

            var flags = VTEncodeInfoFlags()
            let frameProps: CFDictionary? = i == 0
                ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue as Any] as CFDictionary)
                : nil
            let encodeStatus = VTCompressionSessionEncodeFrame(
                session,
                imageBuffer: pb,
                presentationTimeStamp: CMTime(value: Int64(i), timescale: 60),
                duration: CMTime(value: 1, timescale: 60),
                frameProperties: frameProps,
                infoFlagsOut: &flags
            ) { status, _, sampleBuffer in
                guard status == noErr, let sb = sampleBuffer else { return }
                var annexB = Data()
                let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
                if i == 0, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    for paramIdx in 0..<3 {
                        var ptr: UnsafePointer<UInt8>?
                        var size = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt,
                            parameterSetIndex: paramIdx,
                            parameterSetPointerOut: &ptr,
                            parameterSetSizeOut: &size,
                            parameterSetCountOut: nil,
                            nalUnitHeaderLengthOut: nil
                        ) == noErr, let p = ptr {
                            annexB.append(contentsOf: startCode)
                            annexB.append(p, count: size)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(
                        bb,
                        atOffset: 0,
                        lengthAtOffsetOut: nil,
                        totalLengthOut: &totalLen,
                        dataPointerOut: &dataPtr
                    ) == kCMBlockBufferNoErr, let raw = dataPtr {
                        raw.withMemoryRebound(to: UInt8.self, capacity: totalLen) { bytes in
                            var off = 0
                            while off + 4 <= totalLen {
                                let len = (Int(bytes[off]) << 24)
                                    | (Int(bytes[off + 1]) << 16)
                                    | (Int(bytes[off + 2]) << 8)
                                    | Int(bytes[off + 3])
                                off += 4
                                guard len > 0, off + len <= totalLen else { break }
                                annexB.append(contentsOf: startCode)
                                annexB.append(bytes.advanced(by: off), count: len)
                                off += len
                            }
                        }
                    }
                }
                if !annexB.isEmpty {
                    box.packets.append(annexB)
                }
            }
            XCTAssertEqual(encodeStatus, noErr)
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: CMTime(value: Int64(i), timescale: 60))
        }
        return box.packets
    }

    private func sampleCenterPixelRGBA(from image: CGImage) throws -> (r: UInt8, g: UInt8, b: UInt8, a: UInt8) {
        let width = image.width
        let height = image.height
        var rgba = [UInt8](repeating: 0, count: width * height * 4)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        let context = try XCTUnwrap(
            CGContext(
                data: &rgba,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: width * 4,
                space: colorSpace,
                bitmapInfo: bitmapInfo.rawValue
            )
        )
        context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        let offset = ((height / 2) * width + (width / 2)) * 4
        return (rgba[offset], rgba[offset + 1], rgba[offset + 2], rgba[offset + 3])
    }
}
