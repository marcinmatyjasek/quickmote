import CoreGraphics
import CoreMedia
import CoreVideo
import Dispatch
import Foundation
import VideoToolbox

/// Zero-copy slice descriptor referencing a single NAL unit payload (excluding start code)
/// inside an Annex-B byte buffer.
public struct AnnexBNalSlice: Equatable, Sendable {
    public let offset: Int
    public let length: Int
    public let nalType: UInt8

    public init(offset: Int, length: Int, nalType: UInt8) {
        self.offset = offset
        self.length = length
        self.nalType = nalType
    }
}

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

    /// Scans an Annex-B byte stream (supporting both 3-byte `00 00 01` and 4-byte
    /// `00 00 00 01` start codes) and returns slice descriptors without copying NAL bytes.
    public static func scanNalSlices(_ annexB: Data) -> [AnnexBNalSlice] {
        guard annexB.count >= 3 else {
            return []
        }

        return annexB.withUnsafeBytes { rawBuffer -> [AnnexBNalSlice] in
            guard let base = rawBuffer.bindMemory(to: UInt8.self).baseAddress else {
                return []
            }
            var slices: [AnnexBNalSlice] = []
            forEachNalSlice(base: base, count: rawBuffer.count) { slice in
                slices.append(slice)
            }
            return slices
        }
    }

    /// Zero-allocation Annex-B NAL slice scanner over a raw byte buffer.
    ///
    /// Uses `memchr` to jump across non-zero entropy-coded bitstream runs and invokes `body`
    /// once per non-empty NAL payload (excluding start codes).
    static func forEachNalSlice(
        base: UnsafePointer<UInt8>,
        count: Int,
        _ body: (AnnexBNalSlice) -> Void
    ) {
        guard count >= 3 else {
            return
        }

        let baseRaw = UnsafeRawPointer(base)
        var currentNalStart: Int?
        var i = 0

        while i < count {
            guard let zeroPtr = memchr(base.advanced(by: i), 0, count - i) else {
                break
            }
            i = baseRaw.distance(to: UnsafeRawPointer(zeroPtr))
            if i + 3 > count {
                break
            }

            let startCodeLength: Int
            if i + 4 <= count
                && base[i + 1] == 0x00
                && base[i + 2] == 0x00
                && base[i + 3] == 0x01
            {
                startCodeLength = 4
            } else if base[i + 1] == 0x00 && base[i + 2] == 0x01 {
                startCodeLength = 3
            } else {
                i += 1
                continue
            }

            if let nalStart = currentNalStart, i > nalStart {
                body(
                    AnnexBNalSlice(
                        offset: nalStart,
                        length: i - nalStart,
                        nalType: base[nalStart] & 0x1F
                    )
                )
            }
            i += startCodeLength
            currentNalStart = i
        }

        if let nalStart = currentNalStart, count > nalStart {
            body(
                AnnexBNalSlice(
                    offset: nalStart,
                    length: count - nalStart,
                    nalType: base[nalStart] & 0x1F
                )
            )
        }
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

/// Low-latency, in-process Apple `VideoToolbox` H.264 / HEVC Annex-B hardware decoder.
///
/// Designed for single-threaded use on the background stdin reader queue. Decodes
/// baseline/zero-reorder Access Units synchronously (`decode order == display order`)
/// directly into an `IOSurface`-backed `CVPixelBuffer` for zero-copy GPU presentation
/// (with optional `CGImage` conversion via `decode(_:)`).
public final class VideoToolboxH264Decoder {
    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private var activeCodecIsHevc: Bool?
    private var formatDescription: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var seenKeyframe = false
    private var vclSlices: [AnnexBNalSlice] = []

    public init() {}

    deinit {
        invalidate()
    }

    /// Returns `true` when the active `VTDecompressionSession` is running on Apple Silicon /
    /// GPU hardware decode acceleration.
    public var isHardwareAccelerated: Bool {
        guard let activeSession = session else {
            return false
        }
        var rawPtr: UnsafeMutableRawPointer?
        let status = VTSessionCopyProperty(
            activeSession,
            key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
            allocator: kCFAllocatorDefault,
            valueOut: &rawPtr
        )
        guard status == noErr, let ptr = rawPtr else {
            return false
        }
        let cfValue = Unmanaged<CFTypeRef>.fromOpaque(ptr).takeRetainedValue()
        guard CFGetTypeID(cfValue) == CFBooleanGetTypeID() else {
            return false
        }
        return CFBooleanGetValue((cfValue as! CFBoolean))
    }

    /// Invalidates and releases any active `VTDecompressionSession` and resets decoder state.
    public func invalidate() {
        if let activeSession = session {
            VTDecompressionSessionInvalidate(activeSession)
            session = nil
        }
        formatDescription = nil
        vps = nil
        sps = nil
        pps = nil
        activeCodecIsHevc = nil
        seenKeyframe = false
        vclSlices.removeAll(keepingCapacity: false)
    }

    /// Resets keyframe synchronization so non-IDR slices are skipped until the next IDR.
    public func resetKeyframeState() {
        seenKeyframe = false
    }

    /// Invalidates any poisoned `VTDecompressionSession` and resets keyframe synchronization
    /// while preserving cached parameter sets (`vps`/`sps`/`pps`) so the next IDR/IRAP frame
    /// immediately creates a clean hardware decode session even if headers are not repeated.
    public func resetSessionForRecovery() {
        if let activeSession = session {
            VTDecompressionSessionInvalidate(activeSession)
            session = nil
        }
        formatDescription = nil
        seenKeyframe = false
    }

    /// Decodes a single H.264 Annex-B Access Unit packet directly into an `IOSurface`-backed
    /// `CVPixelBuffer` (`DecodedVideoSurface`) without CPU `CGImage` conversion.
    ///
    /// Returns `nil` when parameter sets are not yet available, when the packet contains
    /// no VCL NAL units, or when a non-IDR frame arrives before the first IDR keyframe.
    public func decodeSurface(_ packet: H264FramePacket) throws -> DecodedVideoSurface? {
        let startNs = DispatchTime.now().uptimeNanoseconds

        guard packet.annexBData.count >= 3 else {
            return nil
        }

        if let currentCodec = activeCodecIsHevc, currentCodec != packet.isHevc {
            invalidate()
        }

        // Scan Annex-B NAL slices in one pass without allocating per-NAL Data arrays,
        // update cached parameter sets only on byte mismatch, and copy VCL slices directly
        // into a single AVCC/HVCC CMBlockBuffer.
        let isHevc = packet.isHevc
        let prepared: (
            blockBuffer: CMBlockBuffer,
            sampleSize: Int,
            formatDescription: CMVideoFormatDescription,
            session: VTDecompressionSession,
            hasIdr: Bool
        )? = try packet.annexBData.withUnsafeBytes { rawBuffer in
            guard let base = rawBuffer.bindMemory(to: UInt8.self).baseAddress else {
                return nil
            }

            vclSlices.removeAll(keepingCapacity: true)
            var parameterSetsChanged = false
            var hasIdr = false
            var sawAnyNal = false
            var totalAvccBytes = 0

            AnnexBNalParser.forEachNalSlice(base: base, count: rawBuffer.count) { slice in
                sawAnyNal = true
                if isHevc {
                    let hevcNalType = (base[slice.offset] >> 1) & 0x3F
                    switch hevcNalType {
                    case 32: // VPS
                        let slicePtr = base.advanced(by: slice.offset)
                        if !Self.dataMatchesBytes(vps, base: slicePtr, length: slice.length) {
                            vps = Data(bytes: slicePtr, count: slice.length)
                            parameterSetsChanged = true
                        }
                    case 33: // SPS
                        let slicePtr = base.advanced(by: slice.offset)
                        if !Self.dataMatchesBytes(sps, base: slicePtr, length: slice.length) {
                            sps = Data(bytes: slicePtr, count: slice.length)
                            parameterSetsChanged = true
                        }
                    case 34: // PPS
                        let slicePtr = base.advanced(by: slice.offset)
                        if !Self.dataMatchesBytes(pps, base: slicePtr, length: slice.length) {
                            pps = Data(bytes: slicePtr, count: slice.length)
                            parameterSetsChanged = true
                        }
                    case 16...21: // IRAP keyframe VCL (BLA/IDR/CRA)
                        hasIdr = true
                        vclSlices.append(slice)
                        totalAvccBytes += 4 + slice.length
                    case 0...15: // Non-IRAP VCL slice
                        vclSlices.append(slice)
                        totalAvccBytes += 4 + slice.length
                    default:
                        break
                    }
                } else {
                    switch slice.nalType {
                    case 7: // SPS
                        let slicePtr = base.advanced(by: slice.offset)
                        if !Self.dataMatchesBytes(sps, base: slicePtr, length: slice.length) {
                            sps = Data(bytes: slicePtr, count: slice.length)
                            parameterSetsChanged = true
                        }
                    case 8: // PPS
                        let slicePtr = base.advanced(by: slice.offset)
                        if !Self.dataMatchesBytes(pps, base: slicePtr, length: slice.length) {
                            pps = Data(bytes: slicePtr, count: slice.length)
                            parameterSetsChanged = true
                        }
                    case 5: // IDR slice
                        hasIdr = true
                        vclSlices.append(slice)
                        totalAvccBytes += 4 + slice.length
                    case 1...4: // Non-IDR VCL slice
                        vclSlices.append(slice)
                        totalAvccBytes += 4 + slice.length
                    default:
                        // Skip non-VCL NAL units (SEI=6, AUD=9, filler=12, etc.)
                        break
                    }
                }
            }

            guard sawAnyNal else {
                return nil
            }

            if isHevc {
                if let currentVps = vps,
                   let currentSps = sps,
                   let currentPps = pps,
                   parameterSetsChanged || session == nil
                {
                    try rebuildHevcSession(vps: currentVps, sps: currentSps, pps: currentPps)
                }
            } else if let currentSps = sps, let currentPps = pps, parameterSetsChanged || session == nil {
                try rebuildSession(sps: currentSps, pps: currentPps)
            }

            guard !vclSlices.isEmpty, totalAvccBytes > 0 else {
                return nil
            }

            if !seenKeyframe && !hasIdr {
                return nil
            }

            guard let activeFormatDescription = formatDescription, let activeSession = session else {
                return nil
            }

            let blockBuffer = try makeBlockBuffer(
                from: base,
                vclSlices: vclSlices,
                totalAvccBytes: totalAvccBytes
            )
            return (blockBuffer, totalAvccBytes, activeFormatDescription, activeSession, hasIdr)
        }

        guard let prepared else {
            return nil
        }

        let sampleBuffer = try makeSampleBuffer(
            blockBuffer: prepared.blockBuffer,
            sampleSize: prepared.sampleSize,
            formatDescription: prepared.formatDescription,
            sequence: packet.sequence
        )

        let capture = DecodeOutputCapture()
        var infoFlags = VTDecodeInfoFlags()

        let decodeStatus = VTDecompressionSessionDecodeFrame(
            prepared.session,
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

        if prepared.hasIdr {
            seenKeyframe = true
        }

        Self.ensureBt709ColorAttachmentsIfMissing(on: pixelBuffer)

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

    private static func ensureBt709ColorAttachmentsIfMissing(on pixelBuffer: CVPixelBuffer) {
        if CVBufferCopyAttachment(pixelBuffer, kCVImageBufferYCbCrMatrixKey, nil) == nil {
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferYCbCrMatrixKey,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                .shouldPropagate
            )
        }
        if CVBufferCopyAttachment(pixelBuffer, kCVImageBufferColorPrimariesKey, nil) == nil {
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
                .shouldPropagate
            )
        }
        if CVBufferCopyAttachment(pixelBuffer, kCVImageBufferTransferFunctionKey, nil) == nil {
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferTransferFunction_ITU_R_709_2,
                .shouldPropagate
            )
        }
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

        try createDecompressionSession(for: createdFormatDescription, isHevc: false)
    }

    private func rebuildHevcSession(vps: Data, sps: Data, pps: Data) throws {
        if let activeSession = session {
            VTDecompressionSessionInvalidate(activeSession)
            session = nil
        }
        formatDescription = nil

        var newFormatDescription: CMVideoFormatDescription?
        let formatStatus: OSStatus = vps.withUnsafeBytes { vpsRaw in
            sps.withUnsafeBytes { spsRaw in
                pps.withUnsafeBytes { ppsRaw in
                    guard let vpsPtr = vpsRaw.bindMemory(to: UInt8.self).baseAddress,
                          let spsPtr = spsRaw.bindMemory(to: UInt8.self).baseAddress,
                          let ppsPtr = ppsRaw.bindMemory(to: UInt8.self).baseAddress
                    else {
                        return kCMFormatDescriptionError_InvalidParameter
                    }
                    let pointers: [UnsafePointer<UInt8>] = [vpsPtr, spsPtr, ppsPtr]
                    let sizes: [Int] = [vps.count, sps.count, pps.count]
                    return pointers.withUnsafeBufferPointer { ptrBuf in
                        sizes.withUnsafeBufferPointer { sizeBuf in
                            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                                allocator: kCFAllocatorDefault,
                                parameterSetCount: 3,
                                parameterSetPointers: ptrBuf.baseAddress!,
                                parameterSetSizes: sizeBuf.baseAddress!,
                                nalUnitHeaderLength: 4,
                                extensions: nil,
                                formatDescriptionOut: &newFormatDescription
                            )
                        }
                    }
                }
            }
        }

        guard formatStatus == noErr, let createdFormatDescription = newFormatDescription else {
            throw VideoToolboxDecoderError.formatDescriptionFailed(formatStatus)
        }

        try createDecompressionSession(for: createdFormatDescription, isHevc: true)
    }

    private func createDecompressionSession(
        for createdFormatDescription: CMVideoFormatDescription,
        isHevc: Bool
    ) throws {
        let decoderSpecification: [CFString: Any] = [
            kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: kCFBooleanTrue as Any,
        ]
        let destinationAttributes: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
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
        self.activeCodecIsHevc = isHevc
    }

    private static func dataMatchesBytes(
        _ existing: Data?,
        base: UnsafePointer<UInt8>,
        length: Int
    ) -> Bool {
        guard let existing, existing.count == length else {
            return false
        }
        if length == 0 {
            return true
        }
        return existing.withUnsafeBytes { existingRaw in
            guard let existingBase = existingRaw.baseAddress else {
                return false
            }
            return memcmp(existingBase, base, length) == 0
        }
    }

    private func makeBlockBuffer(
        from annexBBase: UnsafePointer<UInt8>,
        vclSlices: [AnnexBNalSlice],
        totalAvccBytes: Int
    ) throws -> CMBlockBuffer {
        var blockBufferOut: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalAvccBytes,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalAvccBytes,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &blockBufferOut
        )
        guard createStatus == kCMBlockBufferNoErr, let blockBuffer = blockBufferOut else {
            throw VideoToolboxDecoderError.blockBufferFailed(createStatus)
        }

        var lengthAtOffset = 0
        var totalLength = 0
        var dataPointerOut: UnsafeMutablePointer<CChar>?
        let pointerStatus = CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: &lengthAtOffset,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPointerOut
        )
        guard pointerStatus == kCMBlockBufferNoErr,
              let rawDest = dataPointerOut,
              lengthAtOffset >= totalAvccBytes
        else {
            throw VideoToolboxDecoderError.blockBufferFailed(
                pointerStatus == kCMBlockBufferNoErr ? kCMBlockBufferBadLengthParameterErr : pointerStatus
            )
        }

        try rawDest.withMemoryRebound(to: UInt8.self, capacity: totalAvccBytes) { destBase in
            var writeOffset = 0
            for slice in vclSlices {
                guard slice.length > 0, let nalLength = UInt32(exactly: slice.length) else {
                    throw VideoToolboxDecoderError.blockBufferFailed(kCMBlockBufferBadLengthParameterErr)
                }
                destBase[writeOffset] = UInt8(truncatingIfNeeded: nalLength >> 24)
                destBase[writeOffset + 1] = UInt8(truncatingIfNeeded: nalLength >> 16)
                destBase[writeOffset + 2] = UInt8(truncatingIfNeeded: nalLength >> 8)
                destBase[writeOffset + 3] = UInt8(truncatingIfNeeded: nalLength)
                memcpy(
                    destBase.advanced(by: writeOffset + 4),
                    annexBBase.advanced(by: slice.offset),
                    slice.length
                )
                writeOffset += 4 + slice.length
            }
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
