import AVFoundation
import AudioToolbox
import CoreMedia
import Foundation

/// Encoder for the 16-byte big-endian `QMEA` binary audio packet wire format
/// (matching `crates/quickmote-capture/src/linux_isolated.rs` and `macos.rs` byte-for-byte).
///
/// Layout:
/// - `0..4`: ASCII magic `"QMEA"` (`0x51 0x4D 0x45 0x41`)
/// - `4..8`: `payload_len` (`UInt32` big-endian, `1...4096`)
/// - `8..12`: `sample_rate_hz` (`UInt32` big-endian, e.g. `48000`)
/// - `12`: `channels` (`UInt8`, e.g. `2`)
/// - `13`: `codec` (`UInt8`, `1` = Opus)
/// - `14..16`: `reserved` (`UInt16` big-endian, `0`)
/// - `16..16+payload_len`: raw Opus packet bytes
public enum QmeaPacketEncoder {
    /// Four-byte ASCII magic (`"QMEA"`).
    public static let magic: [UInt8] = [0x51, 0x4D, 0x45, 0x41]

    /// Fixed big-endian header length in bytes.
    public static let headerByteCount: Int = 16

    /// Codec identifier for RFC 6716 Opus inside `QMEA` packets.
    public static let codecOpus: UInt8 = 1

    /// Maximum permitted `QMEA` encoded audio payload size in bytes.
    public static let maxPayloadBytes: Int = 4_096

    /// Maximum raw Opus payload fitting in a single Tailscale-safe QUIC datagram
    /// (`TAILSCALE_SAFE_DATAGRAM_BYTES (1150) - AUDIO_DATAGRAM_HEADER_LEN (24) = 1126`).
    public static let maxDatagramPayloadBytes: Int = 1_126

    /// Encodes a compressed Opus packet payload into the exact 16-byte big-endian `QMEA` wire frame.
    public static func encode(
        payload: Data,
        sampleRateHz: UInt32,
        channels: UInt8,
        codec: UInt8 = codecOpus
    ) -> Data {
        var buffer = Data()
        buffer.reserveCapacity(headerByteCount + payload.count)
        buffer.append(contentsOf: magic)
        var payloadLenBE = UInt32(payload.count).bigEndian
        withUnsafeBytes(of: &payloadLenBE) { buffer.append(contentsOf: $0) }
        var sampleRateBE = sampleRateHz.bigEndian
        withUnsafeBytes(of: &sampleRateBE) { buffer.append(contentsOf: $0) }
        buffer.append(channels)
        buffer.append(codec)
        var reservedBE = UInt16(0).bigEndian
        withUnsafeBytes(of: &reservedBE) { buffer.append(contentsOf: $0) }
        buffer.append(payload)
        return buffer
    }
}

/// Errors thrown when initializing [`OpusAudioEncoder`].
public enum OpusAudioEncoderError: Error, Equatable, CustomStringConvertible, Sendable {
    case invalidConfiguration(sampleRateHz: UInt32, channels: UInt8, bitrateBps: Int)
    case converterCreationFailed(sampleRateHz: UInt32, channels: UInt8)
    case bufferAllocationFailed

    public var description: String {
        switch self {
        case .invalidConfiguration(let sampleRateHz, let channels, let bitrateBps):
            return "invalid Opus encoder configuration: \(sampleRateHz) Hz, \(channels) ch, \(bitrateBps) bps"
        case .converterCreationFailed(let sampleRateHz, let channels):
            return "failed to create Apple AVAudioConverter for Opus encoding (\(sampleRateHz) Hz, \(channels) ch)"
        case .bufferAllocationFailed:
            return "failed to allocate AVAudioPCMBuffer for Opus encoding"
        }
    }
}

/// Stateful native macOS Opus encoder backed by Apple's `AVAudioConverter` (`kAudioFormatOpus`).
///
/// Accumulates arbitrary-length incoming Float32 PCM (or ScreenCaptureKit `CMSampleBuffer` audio
/// buffers) into an internal stereo 48 kHz Float32 FIFO and slices exact 20 ms (960-sample) chunks
/// into raw RFC 6716 Opus packets (~96 kbps).
///
/// Instances are not internally synchronized; confine calls to a single serial queue or lock.
public final class OpusAudioEncoder {
    /// Output Opus sample rate in Hz (48 kHz fullband).
    public static let defaultSampleRateHz: UInt32 = 48_000

    /// Output channel count (stereo).
    public static let defaultChannels: UInt8 = 2

    /// Default target Opus bitrate in bits per second (~96 kbps).
    public static let defaultBitrateBps: Int = 96_000

    /// Exact 20 ms Opus frame size at 48 kHz (`48_000 * 0.020 = 960` samples per channel).
    public static let frameSizeSamples: Int = 960

    public let outputSampleRateHz: UInt32
    public let outputChannels: UInt8
    public let bitrateBps: Int

    private let pcmFormat: AVAudioFormat
    private let opusFormat: AVAudioFormat
    private let opusConverter: AVAudioConverter
    private let pcmChunkBuffer: AVAudioPCMBuffer
    private let compressedBuffer: AVAudioCompressedBuffer

    private var fifoLeft: [Float] = []
    private var fifoRight: [Float] = []
    private var fifoReadIndex: Int = 0

    private var cachedResamplerRate: Double?
    private var cachedResampler: AVAudioConverter?
    private var cachedResamplerFormat: AVAudioFormat?

    private var cachedSampleBufferAsbd: AudioStreamBasicDescription?
    private var cachedSampleBufferFormat: AVAudioFormat?
    private var cachedSampleBufferConverter: AVAudioConverter?

    public init(
        sampleRateHz: UInt32 = defaultSampleRateHz,
        channels: UInt8 = defaultChannels,
        bitrateBps: Int = defaultBitrateBps
    ) throws {
        guard sampleRateHz == Self.defaultSampleRateHz,
              channels == Self.defaultChannels,
              bitrateBps >= 6_000 && bitrateBps <= 510_000
        else {
            throw OpusAudioEncoderError.invalidConfiguration(
                sampleRateHz: sampleRateHz,
                channels: channels,
                bitrateBps: bitrateBps
            )
        }

        guard let pcmFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: Double(sampleRateHz),
            channels: AVAudioChannelCount(channels),
            interleaved: false
        ) else {
            throw OpusAudioEncoderError.converterCreationFailed(
                sampleRateHz: sampleRateHz,
                channels: channels
            )
        }

        var opusASBD = AudioStreamBasicDescription(
            mSampleRate: Double(sampleRateHz),
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: UInt32(Self.frameSizeSamples),
            mBytesPerFrame: 0,
            mChannelsPerFrame: UInt32(channels),
            mBitsPerChannel: 0,
            mReserved: 0
        )

        guard let opusFormat = AVAudioFormat(streamDescription: &opusASBD),
              let converter = AVAudioConverter(from: pcmFormat, to: opusFormat)
        else {
            throw OpusAudioEncoderError.converterCreationFailed(
                sampleRateHz: sampleRateHz,
                channels: channels
            )
        }

        converter.bitRate = bitrateBps

        guard let pcmChunkBuffer = AVAudioPCMBuffer(
            pcmFormat: pcmFormat,
            frameCapacity: AVAudioFrameCount(Self.frameSizeSamples)
        ) else {
            throw OpusAudioEncoderError.bufferAllocationFailed
        }

        let maxPacketSize = max(Int(converter.maximumOutputPacketSize), QmeaPacketEncoder.maxPayloadBytes)
        let compressedBuffer = AVAudioCompressedBuffer(
            format: opusFormat,
            packetCapacity: 4,
            maximumPacketSize: maxPacketSize
        )

        self.outputSampleRateHz = sampleRateHz
        self.outputChannels = channels
        self.bitrateBps = bitrateBps
        self.pcmFormat = pcmFormat
        self.opusFormat = opusFormat
        self.opusConverter = converter
        self.pcmChunkBuffer = pcmChunkBuffer
        self.compressedBuffer = compressedBuffer

        self.fifoLeft.reserveCapacity(Self.frameSizeSamples * 4)
        self.fifoRight.reserveCapacity(Self.frameSizeSamples * 4)
    }

    /// Number of 48 kHz stereo frames currently buffered in the internal FIFO.
    public var bufferedFrameCount: Int {
        fifoLeft.count - fifoReadIndex
    }

    /// Resets the internal FIFO and Opus encoder state.
    public func reset() {
        fifoLeft.removeAll(keepingCapacity: true)
        fifoRight.removeAll(keepingCapacity: true)
        fifoReadIndex = 0
        opusConverter.reset()
        cachedResampler?.reset()
        cachedSampleBufferConverter?.reset()
    }

    /// Encodes stereo Float32 PCM arrays at `sampleRate` Hz into zero or more 20 ms raw Opus packets.
    ///
    /// Incoming chunks of arbitrary length are accumulated in an internal FIFO and sliced into exact
    /// 960-sample (20 ms @ 48 kHz) packets; inputs at non-48 kHz sample rates are resampled automatically.
    public func encodePCM(left: [Float], right: [Float], sampleRate: Double) -> [Data] {
        let count = min(left.count, right.count)
        guard count > 0, sampleRate.isFinite, sampleRate > 0 else {
            return []
        }

        return left.withUnsafeBufferPointer { leftBuf in
            right.withUnsafeBufferPointer { rightBuf in
                guard let leftPtr = leftBuf.baseAddress,
                      let rightPtr = rightBuf.baseAddress
                else {
                    return []
                }
                return encodeStereoFloatPointers(
                    left: leftPtr,
                    right: rightPtr,
                    frameCount: count,
                    sampleRate: sampleRate
                )
            }
        }
    }

    /// Extracts PCM audio from a ScreenCaptureKit (or CoreMedia) `CMSampleBuffer` and encodes it
    /// into zero or more 20 ms raw Opus packets.
    ///
    /// Supports non-interleaved and interleaved Float32 PCM as well as arbitrary Linear PCM formats,
    /// channel counts, and sample rates.
    public func encodeSampleBuffer(_ sampleBuffer: CMSampleBuffer) -> [Data] {
        guard CMSampleBufferIsValid(sampleBuffer),
              CMSampleBufferDataIsReady(sampleBuffer)
        else {
            return []
        }

        let numSamples = CMSampleBufferGetNumSamples(sampleBuffer)
        guard numSamples > 0 else {
            return []
        }

        guard let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc)
        else {
            return []
        }

        let asbd = asbdPtr.pointee
        guard asbd.mFormatID == kAudioFormatLinearPCM,
              asbd.mSampleRate.isFinite,
              asbd.mSampleRate > 0,
              asbd.mChannelsPerFrame > 0
        else {
            return []
        }

        var bufferListSizeNeeded = 0
        let sizeStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: &bufferListSizeNeeded,
            bufferListOut: nil,
            bufferListSize: 0,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: nil
        )
        guard sizeStatus == noErr,
              bufferListSizeNeeded >= MemoryLayout<AudioBufferList>.size
        else {
            return []
        }

        let rawABL = UnsafeMutableRawPointer.allocate(
            byteCount: bufferListSizeNeeded,
            alignment: MemoryLayout<AudioBufferList>.alignment
        )
        defer { rawABL.deallocate() }
        let ablPtr = rawABL.bindMemory(to: AudioBufferList.self, capacity: 1)

        var retainedBlockBuffer: CMBlockBuffer?
        let getStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: bufferListSizeNeeded,
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &retainedBlockBuffer
        )
        guard getStatus == noErr else {
            return []
        }

        return withExtendedLifetime(retainedBlockBuffer) {
            encodeAudioBufferList(ablPtr, asbd: asbd, frameCount: numSamples)
        }
    }

    private func encodeAudioBufferList(
        _ ablPtr: UnsafeMutablePointer<AudioBufferList>,
        asbd: AudioStreamBasicDescription,
        frameCount: Int
    ) -> [Data] {
        let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
        guard !buffers.isEmpty else {
            return []
        }

        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        let isBigEndian = (asbd.mFormatFlags & kAudioFormatFlagIsBigEndian) != 0
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        let channels = Int(asbd.mChannelsPerFrame)

        // Fast path: native-endian 32-bit Float PCM (the standard ScreenCaptureKit format).
        if isFloat && !isBigEndian && asbd.mBitsPerChannel == 32 {
            if isNonInterleaved {
                if channels >= 2 && buffers.count >= 2,
                   let leftRaw = buffers[0].mData,
                   let rightRaw = buffers[1].mData
                {
                    let leftCount = Int(buffers[0].mDataByteSize) / MemoryLayout<Float>.size
                    let rightCount = Int(buffers[1].mDataByteSize) / MemoryLayout<Float>.size
                    let count = min(frameCount, leftCount, rightCount)
                    guard count > 0 else { return [] }
                    return encodeStereoFloatPointers(
                        left: leftRaw.assumingMemoryBound(to: Float.self),
                        right: rightRaw.assumingMemoryBound(to: Float.self),
                        frameCount: count,
                        sampleRate: asbd.mSampleRate
                    )
                }
                if channels == 1, let monoRaw = buffers[0].mData {
                    let monoCount = Int(buffers[0].mDataByteSize) / MemoryLayout<Float>.size
                    let count = min(frameCount, monoCount)
                    guard count > 0 else { return [] }
                    let monoPtr = monoRaw.assumingMemoryBound(to: Float.self)
                    return encodeStereoFloatPointers(
                        left: monoPtr,
                        right: monoPtr,
                        frameCount: count,
                        sampleRate: asbd.mSampleRate
                    )
                }
            } else if let raw = buffers[0].mData {
                let strideBytes = MemoryLayout<Float>.size * channels
                let availableFrames = strideBytes > 0 ? Int(buffers[0].mDataByteSize) / strideBytes : 0
                let count = min(frameCount, availableFrames)
                guard count > 0 else { return [] }
                let floatPtr = raw.assumingMemoryBound(to: Float.self)
                if channels == 1 {
                    return encodeStereoFloatPointers(
                        left: floatPtr,
                        right: floatPtr,
                        frameCount: count,
                        sampleRate: asbd.mSampleRate
                    )
                }
                var left = [Float](repeating: 0, count: count)
                var right = [Float](repeating: 0, count: count)
                for i in 0..<count {
                    left[i] = floatPtr[i * channels]
                    right[i] = floatPtr[i * channels + 1]
                }
                return encodePCM(left: left, right: right, sampleRate: asbd.mSampleRate)
            }
        }

        // General Linear PCM fallback (e.g. Int16/Int32/Float64/non-native endianness).
        return encodeViaGeneralPcmConverter(buffers: buffers, asbd: asbd, frameCount: frameCount)
    }

    private func encodeViaGeneralPcmConverter(
        buffers: UnsafeMutableAudioBufferListPointer,
        asbd: AudioStreamBasicDescription,
        frameCount: Int
    ) -> [Data] {
        guard let (inFormat, converter) = sampleBufferConverter(for: asbd) else {
            return []
        }
        guard let inputBuffer = AVAudioPCMBuffer(
            pcmFormat: inFormat,
            frameCapacity: AVAudioFrameCount(frameCount)
        ) else {
            return []
        }
        inputBuffer.frameLength = AVAudioFrameCount(frameCount)
        let dstBuffers = UnsafeMutableAudioBufferListPointer(inputBuffer.mutableAudioBufferList)
        let copyCount = min(buffers.count, dstBuffers.count)
        for i in 0..<copyCount {
            guard let srcData = buffers[i].mData, let dstData = dstBuffers[i].mData else {
                return []
            }
            let bytesToCopy = min(Int(buffers[i].mDataByteSize), Int(dstBuffers[i].mDataByteSize))
            memcpy(dstData, srcData, bytesToCopy)
            dstBuffers[i].mDataByteSize = UInt32(bytesToCopy)
        }

        let ratio = Double(outputSampleRateHz) / asbd.mSampleRate
        let outCapacity = AVAudioFrameCount(max(64, Int(ceil(Double(frameCount) * ratio)) + 64))
        guard let outBuffer = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: outCapacity) else {
            return []
        }

        var supplied = false
        var conversionError: NSError?
        let status = converter.convert(to: outBuffer, error: &conversionError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return inputBuffer
        }
        guard status != .error,
              outBuffer.frameLength > 0,
              let channelData = outBuffer.floatChannelData
        else {
            return []
        }

        appendStereo48kFrames(
            left: channelData[0],
            right: channelData[1],
            frameCount: Int(outBuffer.frameLength)
        )
        return drainFifoToOpus()
    }

    private func encodeStereoFloatPointers(
        left: UnsafePointer<Float>,
        right: UnsafePointer<Float>,
        frameCount: Int,
        sampleRate: Double
    ) -> [Data] {
        guard frameCount > 0 else {
            return []
        }

        if abs(sampleRate - Double(outputSampleRateHz)) < 0.5 {
            appendStereo48kFrames(left: left, right: right, frameCount: frameCount)
        } else {
            resampleStereoFloatTo48k(
                left: left,
                right: right,
                frameCount: frameCount,
                sampleRate: sampleRate
            )
        }

        return drainFifoToOpus()
    }

    private func resampleStereoFloatTo48k(
        left: UnsafePointer<Float>,
        right: UnsafePointer<Float>,
        frameCount: Int,
        sampleRate: Double
    ) {
        guard let (inFormat, resampler) = stereoFloatResampler(for: sampleRate),
              let inBuffer = AVAudioPCMBuffer(
                  pcmFormat: inFormat,
                  frameCapacity: AVAudioFrameCount(frameCount)
              ),
              let inChannels = inBuffer.floatChannelData
        else {
            return
        }

        inBuffer.frameLength = AVAudioFrameCount(frameCount)
        let byteCount = frameCount * MemoryLayout<Float>.size
        memcpy(inChannels[0], left, byteCount)
        memcpy(inChannels[1], right, byteCount)

        let ratio = Double(outputSampleRateHz) / sampleRate
        let outCapacity = AVAudioFrameCount(max(64, Int(ceil(Double(frameCount) * ratio)) + 64))
        guard let outBuffer = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: outCapacity) else {
            return
        }

        var supplied = false
        var conversionError: NSError?
        let status = resampler.convert(to: outBuffer, error: &conversionError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return inBuffer
        }

        guard status != .error,
              outBuffer.frameLength > 0,
              let outChannels = outBuffer.floatChannelData
        else {
            return
        }

        appendStereo48kFrames(
            left: outChannels[0],
            right: outChannels[1],
            frameCount: Int(outBuffer.frameLength)
        )
    }

    private func stereoFloatResampler(for sampleRate: Double) -> (AVAudioFormat, AVAudioConverter)? {
        if let cachedRate = cachedResamplerRate,
           abs(cachedRate - sampleRate) < 0.5,
           let cachedFormat = cachedResamplerFormat,
           let cachedConverter = cachedResampler
        {
            return (cachedFormat, cachedConverter)
        }
        guard let inFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: sampleRate,
            channels: AVAudioChannelCount(outputChannels),
            interleaved: false
        ),
              let converter = AVAudioConverter(from: inFormat, to: pcmFormat)
        else {
            return nil
        }
        cachedResamplerRate = sampleRate
        cachedResamplerFormat = inFormat
        cachedResampler = converter
        return (inFormat, converter)
    }

    private func sampleBufferConverter(
        for asbd: AudioStreamBasicDescription
    ) -> (AVAudioFormat, AVAudioConverter)? {
        if let prev = cachedSampleBufferAsbd,
           prev.mSampleRate == asbd.mSampleRate,
           prev.mFormatID == asbd.mFormatID,
           prev.mFormatFlags == asbd.mFormatFlags,
           prev.mBytesPerPacket == asbd.mBytesPerPacket,
           prev.mFramesPerPacket == asbd.mFramesPerPacket,
           prev.mBytesPerFrame == asbd.mBytesPerFrame,
           prev.mChannelsPerFrame == asbd.mChannelsPerFrame,
           prev.mBitsPerChannel == asbd.mBitsPerChannel,
           let format = cachedSampleBufferFormat,
           let converter = cachedSampleBufferConverter
        {
            return (format, converter)
        }

        var mutableAsbd = asbd
        let inFormat: AVAudioFormat?
        if asbd.mChannelsPerFrame > 2 {
            let layout = AVAudioChannelLayout(
                layoutTag: kAudioChannelLayoutTag_DiscreteInOrder | asbd.mChannelsPerFrame
            )
            inFormat = AVAudioFormat(streamDescription: &mutableAsbd, channelLayout: layout)
        } else {
            inFormat = AVAudioFormat(streamDescription: &mutableAsbd)
        }

        guard let format = inFormat,
              let converter = AVAudioConverter(from: format, to: pcmFormat)
        else {
            return nil
        }

        cachedSampleBufferAsbd = asbd
        cachedSampleBufferFormat = format
        cachedSampleBufferConverter = converter
        return (format, converter)
    }

    private func appendStereo48kFrames(
        left: UnsafePointer<Float>,
        right: UnsafePointer<Float>,
        frameCount: Int
    ) {
        guard frameCount > 0 else { return }
        fifoLeft.append(contentsOf: UnsafeBufferPointer(start: left, count: frameCount))
        fifoRight.append(contentsOf: UnsafeBufferPointer(start: right, count: frameCount))
    }

    private func drainFifoToOpus() -> [Data] {
        var packets: [Data] = []
        let chunkSize = Self.frameSizeSamples
        guard let dstChannels = pcmChunkBuffer.floatChannelData else {
            return []
        }

        while (fifoLeft.count - fifoReadIndex) >= chunkSize {
            let startIdx = fifoReadIndex
            pcmChunkBuffer.frameLength = AVAudioFrameCount(chunkSize)
            let byteCount = chunkSize * MemoryLayout<Float>.size

            fifoLeft.withUnsafeBufferPointer { leftBuf in
                if let base = leftBuf.baseAddress {
                    memcpy(dstChannels[0], base.advanced(by: startIdx), byteCount)
                }
            }
            fifoRight.withUnsafeBufferPointer { rightBuf in
                if let base = rightBuf.baseAddress {
                    memcpy(dstChannels[1], base.advanced(by: startIdx), byteCount)
                }
            }
            fifoReadIndex += chunkSize

            if let encoded = encodeOneChunk() {
                packets.append(contentsOf: encoded)
            }
        }

        if fifoReadIndex == fifoLeft.count {
            fifoLeft.removeAll(keepingCapacity: true)
            fifoRight.removeAll(keepingCapacity: true)
            fifoReadIndex = 0
        } else if fifoReadIndex >= chunkSize * 4 {
            fifoLeft.removeFirst(fifoReadIndex)
            fifoRight.removeFirst(fifoReadIndex)
            fifoReadIndex = 0
        }

        return packets
    }

    private func encodeOneChunk() -> [Data]? {
        compressedBuffer.packetCount = 0
        compressedBuffer.byteLength = 0

        var supplied = false
        var conversionError: NSError?
        let status = opusConverter.convert(to: compressedBuffer, error: &conversionError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return self.pcmChunkBuffer
        }

        guard status != .error else {
            return nil
        }

        let packetCount = Int(compressedBuffer.packetCount)
        guard packetCount > 0 else {
            return nil
        }

        var produced: [Data] = []
        produced.reserveCapacity(packetCount)
        let basePtr = compressedBuffer.data
        let capacityBytes = Int(compressedBuffer.byteCapacity)
        if let descs = compressedBuffer.packetDescriptions {
            for idx in 0..<packetCount {
                let desc = descs[idx]
                let byteCount = Int(desc.mDataByteSize)
                let startOffset = Int(desc.mStartOffset)
                guard byteCount > 0,
                      startOffset >= 0,
                      startOffset + byteCount <= capacityBytes
                else {
                    continue
                }
                produced.append(Data(bytes: basePtr.advanced(by: startOffset), count: byteCount))
            }
        } else if compressedBuffer.byteLength > 0 {
            let len = min(Int(compressedBuffer.byteLength), capacityBytes)
            produced.append(Data(bytes: basePtr, count: len))
        }
        return produced
    }
}
