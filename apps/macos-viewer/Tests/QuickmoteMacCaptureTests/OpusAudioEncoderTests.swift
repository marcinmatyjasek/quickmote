import AVFoundation
import AudioToolbox
import CoreMedia
import Foundation
import XCTest
@testable import QuickmoteMacCaptureCore

final class OpusAudioEncoderTests: XCTestCase {
    // MARK: - QMEA Wire Format

    func testQmeaPacketEncoderMatchesExact16ByteBigEndianLayout() {
        let opusPayload = Data([0xFC, 0x01, 0x02, 0x03, 0x04, 0xAA, 0xBB])
        let wire = QmeaPacketEncoder.encode(
            payload: opusPayload,
            sampleRateHz: 48_000,
            channels: 2
        )

        XCTAssertEqual(wire.count, 16 + opusPayload.count)
        // bytes 0..4: ASCII magic "QMEA"
        XCTAssertEqual(Array(wire[0..<4]), [0x51, 0x4D, 0x45, 0x41])
        // bytes 4..8: payload_len u32 BE (7)
        XCTAssertEqual(Array(wire[4..<8]), [0x00, 0x00, 0x00, 0x07])
        // bytes 8..12: sample_rate_hz u32 BE (48000 = 0x0000BB80)
        XCTAssertEqual(Array(wire[8..<12]), [0x00, 0x00, 0xBB, 0x80])
        // byte 12: channels u8 (2)
        XCTAssertEqual(wire[12], 2)
        // byte 13: codec u8 (1 = Opus)
        XCTAssertEqual(wire[13], 1)
        // bytes 14..16: reserved u16 BE (0)
        XCTAssertEqual(Array(wire[14..<16]), [0x00, 0x00])
        // bytes 16..: raw Opus payload
        XCTAssertEqual(Data(wire[16...]), opusPayload)
    }

    // MARK: - Real Opus Encode -> Decode Round-Trip Proof

    private static func makeStereoOpusDecoder(sampleRate: Double = 48_000.0) throws -> (AVAudioConverter, AVAudioFormat, AVAudioFormat) {
        var opusASBD = AudioStreamBasicDescription(
            mSampleRate: sampleRate,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 0,
            mBytesPerFrame: 0,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 0,
            mReserved: 0
        )
        let inFormat = try XCTUnwrap(AVAudioFormat(streamDescription: &opusASBD))
        let outFormat = try XCTUnwrap(
            AVAudioFormat(
                commonFormat: .pcmFormatFloat32,
                sampleRate: sampleRate,
                channels: 2,
                interleaved: false
            )
        )
        let decoder = try XCTUnwrap(AVAudioConverter(from: inFormat, to: outFormat))
        return (decoder, inFormat, outFormat)
    }

    private static func decodeOpusPacket(
        _ payload: Data,
        using decoder: AVAudioConverter,
        inFormat: AVAudioFormat,
        outFormat: AVAudioFormat
    ) throws -> AVAudioPCMBuffer? {
        let compressed = AVAudioCompressedBuffer(
            format: inFormat,
            packetCapacity: 1,
            maximumPacketSize: max(payload.count, QmeaPacketEncoder.maxPayloadBytes)
        )
        compressed.packetCount = 1
        compressed.byteLength = UInt32(payload.count)
        payload.withUnsafeBytes { raw in
            if let src = raw.baseAddress {
                memcpy(compressed.data, src, payload.count)
            }
        }
        if let descs = compressed.packetDescriptions {
            descs[0] = AudioStreamPacketDescription(
                mStartOffset: 0,
                mVariableFramesInPacket: 0,
                mDataByteSize: UInt32(payload.count)
            )
        }

        let pcmOut = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: outFormat, frameCapacity: 5_760 + 256))
        var supplied = false
        var conversionError: NSError?
        let status = decoder.convert(to: pcmOut, error: &conversionError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return compressed
        }
        XCTAssertNotEqual(status, .error, "Opus decode failed: \(String(describing: conversionError))")
        return pcmOut.frameLength > 0 ? pcmOut : nil
    }

    private static func rms(of samples: [Float]) -> Double {
        guard !samples.isEmpty else { return 0 }
        var sumSq: Double = 0
        for s in samples {
            let d = Double(s)
            sumSq += d * d
        }
        return sqrt(sumSq / Double(samples.count))
    }

    private static func makeSineWave(
        frequencyHz: Double,
        amplitude: Float,
        sampleRate: Double,
        frameCount: Int
    ) -> [Float] {
        var out = [Float](repeating: 0, count: frameCount)
        let angular = 2.0 * Double.pi * frequencyHz / sampleRate
        for i in 0..<frameCount {
            out[i] = amplitude * Float(sin(angular * Double(i)))
        }
        return out
    }

    func testOpusAudioEncoderRoundTrip440HzSineAcrossOddChunkSizes() throws {
        let encoder = try OpusAudioEncoder()
        let sampleRate = 48_000.0
        // Generate 300 ms (14,400 frames = 15 exact 20 ms packets) of 440 Hz 0.5-amplitude stereo sine.
        let totalFrames = 15 * OpusAudioEncoder.frameSizeSamples
        let leftAll = Self.makeSineWave(
            frequencyHz: 440.0,
            amplitude: 0.5,
            sampleRate: sampleRate,
            frameCount: totalFrames
        )
        let rightAll = Self.makeSineWave(
            frequencyHz: 440.0,
            amplitude: 0.5,
            sampleRate: sampleRate,
            frameCount: totalFrames
        )

        // Feed in odd, non-960 chunk sizes to thoroughly exercise the internal 960-sample FIFO.
        let chunkPattern = [512, 300, 1024, 137, 2000, 480, 959, 961]
        var offset = 0
        var patternIndex = 0
        var encodedPackets: [Data] = []

        while offset < totalFrames {
            let chunkLen = min(chunkPattern[patternIndex % chunkPattern.count], totalFrames - offset)
            let leftSlice = Array(leftAll[offset..<(offset + chunkLen)])
            let rightSlice = Array(rightAll[offset..<(offset + chunkLen)])
            encodedPackets.append(
                contentsOf: encoder.encodePCM(left: leftSlice, right: rightSlice, sampleRate: sampleRate)
            )
            offset += chunkLen
            patternIndex += 1
        }

        XCTAssertEqual(encoder.bufferedFrameCount, 0, "15 * 960 frames should drain FIFO completely")
        XCTAssertGreaterThanOrEqual(encodedPackets.count, 10, "Should emit real 20 ms Opus packets")

        for (idx, packet) in encodedPackets.enumerated() {
            XCTAssertGreaterThan(packet.count, 0, "Opus packet \(idx) must be non-empty")
            XCTAssertLessThanOrEqual(
                packet.count,
                QmeaPacketEncoder.maxDatagramPayloadBytes,
                "Opus packet \(idx) (\(packet.count) bytes) must fit in a single Tailscale QUIC datagram (<= 1126 bytes)"
            )
            // RFC 6716 TOC byte bit 2 (0x04) indicates stereo (`s = 1`).
            XCTAssertNotEqual(
                packet[0] & 0x04,
                0,
                "Opus packet \(idx) TOC byte 0x\(String(packet[0], radix: 16)) should indicate stereo"
            )
        }

        // Decode every produced Opus packet back via Apple's AVAudioConverter and verify decoded PCM RMS > 0.1.
        let (decoder, inFormat, outFormat) = try Self.makeStereoOpusDecoder(sampleRate: sampleRate)
        var decodedLeft: [Float] = []
        var decodedRight: [Float] = []
        for packet in encodedPackets {
            if let pcm = try Self.decodeOpusPacket(packet, using: decoder, inFormat: inFormat, outFormat: outFormat),
               let channels = pcm.floatChannelData
            {
                let n = Int(pcm.frameLength)
                decodedLeft.append(contentsOf: UnsafeBufferPointer(start: channels[0], count: n))
                decodedRight.append(contentsOf: UnsafeBufferPointer(start: channels[1], count: n))
            }
        }

        XCTAssertGreaterThan(decodedLeft.count, 4_800, "Decoded PCM should contain >100 ms of audio")
        let leftRms = Self.rms(of: decodedLeft)
        let rightRms = Self.rms(of: decodedRight)
        // A 0.5-amplitude sine wave has theoretical RMS = 0.5 / sqrt(2) ~= 0.3535.
        XCTAssertGreaterThan(leftRms, 0.1, "Decoded left channel RMS must exceed 0.1 (got \(leftRms))")
        XCTAssertGreaterThan(rightRms, 0.1, "Decoded right channel RMS must exceed 0.1 (got \(rightRms))")
        XCTAssertLessThan(leftRms, 0.6, "Decoded left channel RMS must stay unclipped (got \(leftRms))")

        // Verify the decoded steady-state tone frequency is ~440 Hz via zero-crossing rate.
        let steadyStart = min(1_920, decodedLeft.count / 2)
        let steadySlice = Array(decodedLeft[steadyStart...])
        var zeroCrossings = 0
        for i in 1..<steadySlice.count {
            if (steadySlice[i - 1] < 0 && steadySlice[i] >= 0)
                || (steadySlice[i - 1] >= 0 && steadySlice[i] < 0)
            {
                zeroCrossings += 1
            }
        }
        let durationSec = Double(steadySlice.count) / sampleRate
        let measuredHz = Double(zeroCrossings) / (2.0 * durationSec)
        XCTAssertEqual(measuredHz, 440.0, accuracy: 25.0, "Decoded tone should be ~440 Hz (got \(measuredHz) Hz)")
    }

    func testOpusAudioEncoderHandlesNonInterleavedAndInterleavedSampleBuffers() throws {
        let sampleRate = 48_000.0
        let frameCount = 1_024
        let left = Self.makeSineWave(frequencyHz: 440.0, amplitude: 0.5, sampleRate: sampleRate, frameCount: frameCount)
        let right = Self.makeSineWave(frequencyHz: 440.0, amplitude: 0.5, sampleRate: sampleRate, frameCount: frameCount)

        // 1. Non-interleaved Float32 stereo CMSampleBuffer (exact ScreenCaptureKit format)
        let nonInterleavedEncoder = try OpusAudioEncoder()
        var nonInterleavedPackets: [Data] = []
        for _ in 0..<4 {
            let sb = try Self.makeNonInterleavedStereoSampleBuffer(left: left, right: right, sampleRate: sampleRate)
            nonInterleavedPackets.append(contentsOf: nonInterleavedEncoder.encodeSampleBuffer(sb))
        }
        XCTAssertGreaterThanOrEqual(nonInterleavedPackets.count, 3)
        for pkt in nonInterleavedPackets {
            XCTAssertGreaterThan(pkt.count, 0)
            XCTAssertLessThanOrEqual(pkt.count, QmeaPacketEncoder.maxDatagramPayloadBytes)
        }

        // 2. Interleaved Float32 stereo CMSampleBuffer
        let interleavedEncoder = try OpusAudioEncoder()
        var interleavedPackets: [Data] = []
        for _ in 0..<4 {
            let sb = try Self.makeInterleavedStereoSampleBuffer(left: left, right: right, sampleRate: sampleRate)
            interleavedPackets.append(contentsOf: interleavedEncoder.encodeSampleBuffer(sb))
        }
        XCTAssertGreaterThanOrEqual(interleavedPackets.count, 3)

        // Decode non-interleaved output and verify real sine audio energy.
        let (decoder, inFormat, outFormat) = try Self.makeStereoOpusDecoder(sampleRate: sampleRate)
        var decodedLeft: [Float] = []
        for pkt in nonInterleavedPackets {
            if let pcm = try Self.decodeOpusPacket(pkt, using: decoder, inFormat: inFormat, outFormat: outFormat),
               let channels = pcm.floatChannelData
            {
                decodedLeft.append(contentsOf: UnsafeBufferPointer(start: channels[0], count: Int(pcm.frameLength)))
            }
        }
        XCTAssertGreaterThan(Self.rms(of: decodedLeft), 0.1)
    }

    func testOpusAudioEncoderResamples44_1kHzInput() throws {
        let encoder = try OpusAudioEncoder()
        let srcRate = 44_100.0
        let totalFrames = 4_410 // 100 ms -> ~5 x 20 ms Opus packets @ 48 kHz
        let left = Self.makeSineWave(frequencyHz: 440.0, amplitude: 0.5, sampleRate: srcRate, frameCount: totalFrames)
        let right = Self.makeSineWave(frequencyHz: 440.0, amplitude: 0.5, sampleRate: srcRate, frameCount: totalFrames)

        let packets = encoder.encodePCM(left: left, right: right, sampleRate: srcRate)
        XCTAssertGreaterThanOrEqual(packets.count, 3)
        for pkt in packets {
            XCTAssertGreaterThan(pkt.count, 0)
            XCTAssertLessThanOrEqual(pkt.count, QmeaPacketEncoder.maxDatagramPayloadBytes)
        }
    }

    // MARK: - CMSampleBuffer Helpers

    private static func makeNonInterleavedStereoSampleBuffer(
        left: [Float],
        right: [Float],
        sampleRate: Double
    ) throws -> CMSampleBuffer {
        let frameCount = min(left.count, right.count)
        let planeBytes = frameCount * MemoryLayout<Float>.size
        var asbd = AudioStreamBasicDescription(
            mSampleRate: sampleRate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: UInt32(MemoryLayout<Float>.size),
            mFramesPerPacket: 1,
            mBytesPerFrame: UInt32(MemoryLayout<Float>.size),
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0
        )

        var formatDesc: CMAudioFormatDescription?
        let fmtStatus = CMAudioFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            asbd: &asbd,
            layoutSize: 0,
            layout: nil,
            magicCookieSize: 0,
            magicCookie: nil,
            extensions: nil,
            formatDescriptionOut: &formatDesc
        )
        XCTAssertEqual(fmtStatus, noErr)
        let audioFormatDesc = try XCTUnwrap(formatDesc)

        var rawData = Data(capacity: planeBytes * 2)
        left.prefix(frameCount).withUnsafeBytes { rawData.append(contentsOf: $0) }
        right.prefix(frameCount).withUnsafeBytes { rawData.append(contentsOf: $0) }

        var blockBuffer: CMBlockBuffer?
        let bbStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: rawData.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: rawData.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        XCTAssertEqual(bbStatus, kCMBlockBufferNoErr)
        let bb = try XCTUnwrap(blockBuffer)
        let replaceStatus = rawData.withUnsafeBytes { ptr in
            CMBlockBufferReplaceDataBytes(
                with: ptr.baseAddress!,
                blockBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: rawData.count
            )
        }
        XCTAssertEqual(replaceStatus, kCMBlockBufferNoErr)

        var sampleBuffer: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: CMTimeScale(sampleRate)),
            presentationTimeStamp: .zero,
            decodeTimeStamp: .invalid
        )
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: audioFormatDesc,
            sampleCount: frameCount,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 0,
            sampleSizeArray: nil,
            sampleBufferOut: &sampleBuffer
        )
        XCTAssertEqual(sbStatus, noErr)
        return try XCTUnwrap(sampleBuffer)
    }

    private static func makeInterleavedStereoSampleBuffer(
        left: [Float],
        right: [Float],
        sampleRate: Double
    ) throws -> CMSampleBuffer {
        let frameCount = min(left.count, right.count)
        let bytesPerFrame = MemoryLayout<Float>.size * 2
        var asbd = AudioStreamBasicDescription(
            mSampleRate: sampleRate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: UInt32(bytesPerFrame),
            mFramesPerPacket: 1,
            mBytesPerFrame: UInt32(bytesPerFrame),
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0
        )

        var formatDesc: CMAudioFormatDescription?
        let fmtStatus = CMAudioFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            asbd: &asbd,
            layoutSize: 0,
            layout: nil,
            magicCookieSize: 0,
            magicCookie: nil,
            extensions: nil,
            formatDescriptionOut: &formatDesc
        )
        XCTAssertEqual(fmtStatus, noErr)
        let audioFormatDesc = try XCTUnwrap(formatDesc)

        var interleaved = [Float](repeating: 0, count: frameCount * 2)
        for i in 0..<frameCount {
            interleaved[i * 2] = left[i]
            interleaved[i * 2 + 1] = right[i]
        }
        let totalBytes = interleaved.count * MemoryLayout<Float>.size

        var blockBuffer: CMBlockBuffer?
        let bbStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalBytes,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalBytes,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        XCTAssertEqual(bbStatus, kCMBlockBufferNoErr)
        let bb = try XCTUnwrap(blockBuffer)
        let replaceStatus = interleaved.withUnsafeBytes { ptr in
            CMBlockBufferReplaceDataBytes(
                with: ptr.baseAddress!,
                blockBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: totalBytes
            )
        }
        XCTAssertEqual(replaceStatus, kCMBlockBufferNoErr)

        var sampleBuffer: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: CMTimeScale(sampleRate)),
            presentationTimeStamp: .zero,
            decodeTimeStamp: .invalid
        )
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: audioFormatDesc,
            sampleCount: frameCount,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 0,
            sampleSizeArray: nil,
            sampleBufferOut: &sampleBuffer
        )
        XCTAssertEqual(sbStatus, noErr)
        return try XCTUnwrap(sampleBuffer)
    }
}
