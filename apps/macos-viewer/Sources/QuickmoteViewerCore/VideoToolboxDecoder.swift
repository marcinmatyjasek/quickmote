import CoreGraphics
import CoreMedia
import CoreVideo
import Dispatch
import Foundation
import VideoToolbox

/// Utilities for parsing H.264 Annex-B byte streams and building AVCC length-prefixed
/// sample payloads expected by Apple `VideoToolbox`.
public struct AnnexBNalParser {
    /// Splits an Annex-B byte stream (supporting both 3-byte `00 00 01` and 4-byte
    /// `00 00 00 01` start codes) into raw NAL units without start codes, skipping empty slices.
    public static func parseNalUnits(_ annexB: Data) -> [Data] {
        guard annexB.count >= 3 else {
            return []
        }

        return annexB.withUnsafeBytes { rawBuffer -> [Data] in
            guard let base = rawBuffer.bindMemory(to: UInt8.self).baseAddress else {
                return []
            }
            let count = rawBuffer.count
            var nals: [Data] = []
            var currentNalStart: Int?
            var i = 0

            while i < count {
                let startCodeLength: Int
                if i + 4 <= count
                    && base[i] == 0x00
                    && base[i + 1] == 0x00
                    && base[i + 2] == 0x00
                    && base[i + 3] == 0x01
                {
                    startCodeLength = 4
                } else if i + 3 <= count
                    && base[i] == 0x00
                    && base[i + 1] == 0x00
                    && base[i + 2] == 0x01
                {
                    startCodeLength = 3
                } else {
                    i += 1
                    continue
                }

                if let nalStart = currentNalStart, i > nalStart {
                    nals.append(Data(bytes: base + nalStart, count: i - nalStart))
                }
                i += startCodeLength
                currentNalStart = i
            }

            if let nalStart = currentNalStart, count > nalStart {
                nals.append(Data(bytes: base + nalStart, count: count - nalStart))
            }

            return nals
        }
    }

    /// Returns the 5-bit H.264 NAL unit type (`nal[0] & 0x1F`), or `0` for empty input.
    public static func nalUnitType(_ nal: Data) -> UInt8 {
        guard let firstByte = nal.first else {
            return 0
        }
        return firstByte & 0x1F
    }

    /// Packs VCL NAL units into AVCC format (each prefixed with a 4-byte big-endian length).
    public static func buildAvccSampleData(from vclNals: [Data]) -> Data {
        var totalBytes = 0
        for nal in vclNals where !nal.isEmpty {
            totalBytes += 4 + nal.count
        }
        var out = Data()
        out.reserveCapacity(totalBytes)
        for nal in vclNals where !nal.isEmpty {
            var lengthBE = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &lengthBE) { out.append(contentsOf: $0) }
            out.append(nal)
        }
        return out
    }
}

/// Zero-copy decoded video frame backed by an `IOSurface`-enabled `CVPixelBuffer`,
/// ready for direct GPU presentation via `CALayer.contents` without CPU copies.
public struct DecodedVideoSurface: @unchecked Sendable {
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let pixelBuffer: CVPixelBuffer
    public let decodeDurationUs: UInt64

    public init(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        pixelBuffer: CVPixelBuffer,
        decodeDurationUs: UInt64
    ) {
        self.sequence = sequence
        self.width = width
        self.height = height
        self.pixelBuffer = pixelBuffer
        self.decodeDurationUs = decodeDurationUs
    }

    /// Returns the underlying `IOSurface` object accepted directly by `CALayer.contents`
    /// for zero-copy GPU presentation, or `nil` if the buffer is not `IOSurface`-backed.
    public var ioSurfaceObject: AnyObject? {
        CVPixelBufferGetIOSurface(pixelBuffer)?.takeUnretainedValue()
    }

    /// Lazily creates a `CGImage` fallback via `VTCreateCGImageFromCVPixelBuffer`
    /// only when a caller explicitly requests a `CGImage`.
    public func makeCGImage() -> CGImage? {
        var cgImageOut: CGImage?
        let status = VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer,
            options: nil,
            imageOut: &cgImageOut
        )
        guard status == noErr else {
            return nil
        }
        return cgImageOut
    }
}

/// Decoded video frame produced in-process by `VideoToolboxH264Decoder`.
public struct DecodedVideoImage: @unchecked Sendable {
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let image: CGImage
    public let decodeDurationUs: UInt64

    public init(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        image: CGImage,
        decodeDurationUs: UInt64
    ) {
        self.sequence = sequence
        self.width = width
        self.height = height
        self.image = image
        self.decodeDurationUs = decodeDurationUs
    }
}

/// Errors thrown by `VideoToolboxH264Decoder`.
public enum VideoToolboxDecoderError: Error, Equatable, CustomStringConvertible, Sendable {
    case formatDescriptionFailed(OSStatus)
    case sessionCreationFailed(OSStatus)
    case blockBufferFailed(OSStatus)
    case sampleBufferFailed(OSStatus)
    case decodeFailed(OSStatus)
    case imageConversionFailed(OSStatus)

    public var description: String {
        switch self {
        case .formatDescriptionFailed(let status):
            return "CMVideoFormatDescriptionCreateFromH264ParameterSets failed (OSStatus \(status))"
        case .sessionCreationFailed(let status):
            return "VTDecompressionSessionCreate failed (OSStatus \(status))"
        case .blockBufferFailed(let status):
            return "CMBlockBuffer creation failed (OSStatus \(status))"
        case .sampleBufferFailed(let status):
            return "CMSampleBufferCreateReady failed (OSStatus \(status))"
        case .decodeFailed(let status):
            return "VTDecompressionSessionDecodeFrame failed (OSStatus \(status))"
        case .imageConversionFailed(let status):
            return "VTCreateCGImageFromCVPixelBuffer failed (OSStatus \(status))"
        }
    }
}

/// Low-latency, in-process Apple `VideoToolbox` H.264 Annex-B hardware decoder.
///
/// Designed for single-threaded use on the background stdin reader queue. Decodes
/// baseline/zero-reorder Access Units synchronously (`decode order == display order`)
/// directly into an `IOSurface`-backed `CVPixelBuffer` for zero-copy GPU presentation
/// (with optional `CGImage` conversion via `decode(_:)`).
public final class VideoToolboxH264Decoder {
    private var sps: Data?
    private var pps: Data?
    private var formatDescription: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var seenKeyframe = false

    public init() {}

    deinit {
        invalidate()
    }

    /// Invalidates and releases any active `VTDecompressionSession` and resets decoder state.
    public func invalidate() {
        if let activeSession = session {
            VTDecompressionSessionInvalidate(activeSession)
            session = nil
        }
        formatDescription = nil
        sps = nil
        pps = nil
        seenKeyframe = false
    }

    /// Resets keyframe synchronization so non-IDR slices are skipped until the next IDR.
    public func resetKeyframeState() {
        seenKeyframe = false
    }

    /// Decodes a single H.264 Annex-B Access Unit packet directly into an `IOSurface`-backed
    /// `CVPixelBuffer` (`DecodedVideoSurface`) without CPU `CGImage` conversion.
    ///
    /// Returns `nil` when parameter sets are not yet available, when the packet contains
    /// no VCL NAL units, or when a non-IDR frame arrives before the first IDR keyframe.
    public func decodeSurface(_ packet: H264FramePacket) throws -> DecodedVideoSurface? {
        let startNs = DispatchTime.now().uptimeNanoseconds

        let nals = AnnexBNalParser.parseNalUnits(packet.annexBData)
        guard !nals.isEmpty else {
            return nil
        }

        var vclNals: [Data] = []
        var parameterSetsChanged = false
        var hasIdr = false

        for nal in nals {
            let nalType = AnnexBNalParser.nalUnitType(nal)
            switch nalType {
            case 7: // SPS
                if sps != nal {
                    sps = nal
                    parameterSetsChanged = true
                }
            case 8: // PPS
                if pps != nal {
                    pps = nal
                    parameterSetsChanged = true
                }
            case 5: // IDR slice
                hasIdr = true
                vclNals.append(nal)
            case 1...4: // Non-IDR VCL slice
                vclNals.append(nal)
            default:
                // Skip non-VCL NAL units (SEI=6, AUD=9, filler=12, etc.)
                break
            }
        }

        if let currentSps = sps, let currentPps = pps, parameterSetsChanged || session == nil {
            try rebuildSession(sps: currentSps, pps: currentPps)
        }

        guard !vclNals.isEmpty else {
            return nil
        }

        if !seenKeyframe && !hasIdr {
            return nil
        }

        guard let activeFormatDescription = formatDescription, let activeSession = session else {
            return nil
        }

        let avccData = AnnexBNalParser.buildAvccSampleData(from: vclNals)
        guard !avccData.isEmpty else {
            return nil
        }

        let blockBuffer = try makeBlockBuffer(from: avccData)
        let sampleBuffer = try makeSampleBuffer(
            blockBuffer: blockBuffer,
            sampleSize: avccData.count,
            formatDescription: activeFormatDescription,
            sequence: packet.sequence
        )

        let capture = DecodeOutputCapture()
        var infoFlags = VTDecodeInfoFlags()

        let decodeStatus = VTDecompressionSessionDecodeFrame(
            activeSession,
            sampleBuffer: sampleBuffer,
            flags: [],
            infoFlagsOut: &infoFlags
        ) { status, _, imageBuffer, _, _ in
            capture.callbackInvoked = true
            capture.callbackStatus = status
            guard status == noErr, let pixelBuffer = imageBuffer else {
                return
            }
            capture.pixelBuffer = pixelBuffer
        }

        guard decodeStatus == noErr else {
            seenKeyframe = false
            throw VideoToolboxDecoderError.decodeFailed(decodeStatus)
        }
        guard capture.callbackInvoked else {
            return nil
        }
        guard capture.callbackStatus == noErr else {
            seenKeyframe = false
            throw VideoToolboxDecoderError.decodeFailed(capture.callbackStatus)
        }
        guard let pixelBuffer = capture.pixelBuffer else {
            return nil
        }

        if hasIdr {
            seenKeyframe = true
        }

        let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs
        let decodeDurationUs = max(1, elapsedNs / 1_000)

        return DecodedVideoSurface(
            sequence: packet.sequence,
            width: UInt32(CVPixelBufferGetWidth(pixelBuffer)),
            height: UInt32(CVPixelBufferGetHeight(pixelBuffer)),
            pixelBuffer: pixelBuffer,
            decodeDurationUs: decodeDurationUs
        )
    }

    /// Decodes a single H.264 Annex-B Access Unit packet into a `DecodedVideoImage`.
    ///
    /// Returns `nil` when parameter sets are not yet available, when the packet contains
    /// no VCL NAL units, or when a non-IDR frame arrives before the first IDR keyframe.
    public func decode(_ packet: H264FramePacket) throws -> DecodedVideoImage? {
        let startNs = DispatchTime.now().uptimeNanoseconds
        guard let surface = try decodeSurface(packet) else {
            return nil
        }

        var cgImageOut: CGImage?
        let imageStatus = VTCreateCGImageFromCVPixelBuffer(
            surface.pixelBuffer,
            options: nil,
            imageOut: &cgImageOut
        )
        guard imageStatus == noErr, let image = cgImageOut else {
            throw VideoToolboxDecoderError.imageConversionFailed(imageStatus)
        }

        let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs
        let decodeDurationUs = max(1, elapsedNs / 1_000)

        return DecodedVideoImage(
            sequence: surface.sequence,
            width: UInt32(image.width),
            height: UInt32(image.height),
            image: image,
            decodeDurationUs: decodeDurationUs
        )
    }

    private func rebuildSession(sps: Data, pps: Data) throws {
        if let activeSession = session {
            VTDecompressionSessionInvalidate(activeSession)
            session = nil
        }
        formatDescription = nil

        var newFormatDescription: CMVideoFormatDescription?
        let formatStatus: OSStatus = sps.withUnsafeBytes { spsRaw in
            pps.withUnsafeBytes { ppsRaw in
                guard let spsPtr = spsRaw.bindMemory(to: UInt8.self).baseAddress,
                      let ppsPtr = ppsRaw.bindMemory(to: UInt8.self).baseAddress
                else {
                    return kCMFormatDescriptionError_InvalidParameter
                }
                let pointers: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                let sizes: [Int] = [sps.count, pps.count]
                return pointers.withUnsafeBufferPointer { ptrBuf in
                    sizes.withUnsafeBufferPointer { sizeBuf in
                        CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 2,
                            parameterSetPointers: ptrBuf.baseAddress!,
                            parameterSetSizes: sizeBuf.baseAddress!,
                            nalUnitHeaderLength: 4,
                            formatDescriptionOut: &newFormatDescription
                        )
                    }
                }
            }
        }

        guard formatStatus == noErr, let createdFormatDescription = newFormatDescription else {
            throw VideoToolboxDecoderError.formatDescriptionFailed(formatStatus)
        }

        let decoderSpecification: [CFString: Any] = [
            kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: kCFBooleanTrue as Any,
        ]
        let destinationAttributes: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any],
        ]

        var newSession: VTDecompressionSession?
        let sessionStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: createdFormatDescription,
            decoderSpecification: decoderSpecification as CFDictionary,
            imageBufferAttributes: destinationAttributes as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        )

        guard sessionStatus == noErr, let createdSession = newSession else {
            throw VideoToolboxDecoderError.sessionCreationFailed(sessionStatus)
        }

        _ = VTSessionSetProperty(
            createdSession,
            key: kVTDecompressionPropertyKey_RealTime,
            value: kCFBooleanTrue
        )

        self.formatDescription = createdFormatDescription
        self.session = createdSession
    }

    private func makeBlockBuffer(from avccData: Data) throws -> CMBlockBuffer {
        var blockBufferOut: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avccData.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avccData.count,
            flags: 0,
            blockBufferOut: &blockBufferOut
        )
        guard createStatus == kCMBlockBufferNoErr, let blockBuffer = blockBufferOut else {
            throw VideoToolboxDecoderError.blockBufferFailed(createStatus)
        }

        let copyStatus: OSStatus = avccData.withUnsafeBytes { rawBytes in
            guard let baseAddress = rawBytes.baseAddress else {
                return kCMBlockBufferBadLengthParameterErr
            }
            return CMBlockBufferReplaceDataBytes(
                with: baseAddress,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: avccData.count
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else {
            throw VideoToolboxDecoderError.blockBufferFailed(copyStatus)
        }

        return blockBuffer
    }

    private func makeSampleBuffer(
        blockBuffer: CMBlockBuffer,
        sampleSize: Int,
        formatDescription: CMVideoFormatDescription,
        sequence: UInt64
    ) throws -> CMSampleBuffer {
        var sampleSizeValue = sampleSize
        var timingInfo = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: Int64(bitPattern: sequence), timescale: 60),
            decodeTimeStamp: .invalid
        )
        var sampleBufferOut: CMSampleBuffer?
        let status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: formatDescription,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timingInfo,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSizeValue,
            sampleBufferOut: &sampleBufferOut
        )
        guard status == noErr, let sampleBuffer = sampleBufferOut else {
            throw VideoToolboxDecoderError.sampleBufferFailed(status)
        }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }

        return sampleBuffer
    }
}

/// Synchronous decode callback capture box used only within a single
/// `VTDecompressionSessionDecodeFrame` call (`flags: []`, completes before returning).
private final class DecodeOutputCapture: @unchecked Sendable {
    var callbackInvoked = false
    var callbackStatus: OSStatus = noErr
    var pixelBuffer: CVPixelBuffer?
}
