import AVFoundation
import Combine
import Foundation
import XCTest
@testable import QuickmoteViewerCore
@testable import QuickmoteViewerUI

final class RemoteAudioPlayerTests: XCTestCase {
    // Real RFC 6716 raw Opus packets generated with:
    //   ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.2,volume=4" \
    //          -ac 2 -c:a libopus -frame_duration 20 -f ogg -
    // and extracted verbatim from the Ogg Opus audio pages.
    private static let realStereo20msOpusPacketsHex: [String] = [
        // Packet 0 (454 bytes, TOC=0xFC: CELT fullband, stereo, 20 ms, 1 frame)
        "fc7b193dac4fb601b523938b521bb61f7b22dac0dd206700ad808a76ff446e73865798b51bf46fc90563e3bd7886a6b79dfa9224c790c9bc01302f674b8e0002d8fe292f2d8769b808c239cc5b6e465cbc0871e9e821c6950bb9290d91f16269db69968719bb0cfc9ad9cfdaf314202ec98011c2bf79a266e904be4e0c104e74df815c9bb7452e08cac3dca7d950c3a8861d11e724cad40654273796414d1dbb83338c316f447d10017a4a6f276dcb4447bb76198f3d09e10f62f176ef91fb80098b8242f9c53b47185de8484094e2b97a0e53454a8f003c7044ad38cb28110626f44c57dad3cc3f32638e2e42f7a276c06162e4e4dffd4812245c020d626535d3b841fc4783fba4228ea7535700b3c2d707dd78638f14373cfaea1cb4e98972ea1cb27254d538374a6dbc69e40acbcce6a98c1999dc48fb09760cb5d98aaf61ec8221cfa344c5bd10e7d010031b91e7af69ca43eabd5225f61c711bd5f15fcaa764c6d83d26ba34ac82a438d9091e82f90e87d7511d67f1d21be83793f39a0e17bb2c1cdafb4881001c09d4f96ac2b666dc3db3cba170bc775a2ec4c4df03f84ac75cc15e63ed51ef43cb720b7abed164c19bf520e0fc8bfc991bd92ffffc9fe89d806dbff0",
        // Packet 1 (306 bytes, TOC=0xFC: CELT fullband, stereo, 20 ms, 1 frame)
        "fcb02ec30807a10aa155bf6c80206c114926482b18532934882081f16a97da6f19d65bb92df4d5daffc83343dd1aef3438b00e3391a4f3ed04869014a5986f84e17fd1e2919ece298b3a87e65d7835ab49ffbf5cc5700220e07855e58f334b79f210cd444e716c32a5d3ebf613d7b0736ec5036cf670fc1d8383ff3493725e480fdd364ae80e1ef731852e1a10ef73e83fe9be344f87f2a15c072568405c16e9fdeade2753a7efa73d9c81626a936c482f99410632b62c148b708f57861f8f437899de59c073f6c70ddd2fd9a247ba654b869a3e6ba2c144b1a43546c53a2a634979f35e310b728f726827468ee8433ada2ca595ac1bb7d802f8e19c8bc7d77f271987fbaccc8d8ec153914d0cca90378688491e79e7d5bb22c830140081919327eded27e07d537fccf38005ac529cf9e7ee",
        // Packet 2 (307 bytes, TOC=0xFC: CELT fullband, stereo, 20 ms, 1 frame)
        "fcb02ec2da45de4c76d3bb9071774b5cb140b93d0dd0d205ca52714ba6ca115039a63bdb9a51c6f79d9d60afcaa818c185c7523f25f13ff8ccfab4eda08b52a6c13e5ca0b2424448f6eeda02c2d8d42c3b55de7097ae9c8635a7578edbcffe6689c9a1bb7cce312c1a2dd86fb105ad20f9c7e731636c66770d3dc021e7070abdfe40f691946f4416f2a5493d159644183b45fab05fa6f1a4fda42a63397224674fad774710a3a51e88fc55c0b9932729e642f56adc82b9955558ec6baff9e4ab3ac43f3fe1fc0356cee36319f462ca91906c99b0ffc8cc025504c625718b037445334b50c773889c239fc1c29031f6bedcdfc09253f6565ff2ed6d93a55aab4c60ff55bf4391876e66c6b7c43d1709892191160d089812b352ac87f1f3ffe00067b5b6b606cdfa849fbb8c77b8c6d6c213cfee",
    ]

    // Real 10 ms (480 frames), 40 ms (1920 frames), and 60 ms (2880 frames) stereo 48 kHz Opus packets.
    private static let realStereo10msOpusPacketHex =
        "f4ad56ca5d9715821f7a9a5f4ba01b035bf032576ed320e195526c22c1fc651087fd67b43aff0c617bd36ddb10c9c65686f9960f4990c341607f8a6f6c37055ab5a4afb91ca4b886f601e84edce115f65972e1e836f3408db0b2e5af631d1a85464c09671e4fa65b60405d0002ffe1e7800dccc425ee"
    private static let realStereo40msOpusPacketHex =
        "fdb02ec2da45de4c76d3bb9071774b5cb140b93d0dd0d205ca52b0ec02d30ed58b080843e72200fb809df38b91f0f5db3d39fc70dab1853231ef77f7f0a73922f8cc49934720bdbf4e1dcc2a062f3ad7dc87b3e96bd0ba426a395822673d365157ff4384665a8cbbeae092b5f2a555e0ac77dae856d896cef04bf56189aaccb04965ac2f7a192020a3c6226eb2d14780fee5bcb076cbf2ccb6bdd4d4e9eea1cd8daad397b808607f4f8339d6292005a4fc0e13e0164176b00ecd0c765ed7f86ea379a043bce27409c376f2a57baef87e8c383a5eb8c7369c326b447afff80013b5b4d87afa857f208dee31b5b084e7eeac9d7b77e0d2ecfd1f9452bb49ab30125c715448c88c6d09724f62c2c0d9c1cf6db3d759c5d98a3a6b30ca02a514b4ec5a5ebd77234ee65874e4479116dfa4d0017e5d8ae885ecb1019dfaa9790618376c8acabda1d4f268767f4f43e09f13c0e2dda8d0e27a43a8532a0eb7e53e67e1b942323bd6f28b33286fe0c09c5768071517eeca936283f980d49f3382db98093a366bebf3f45eb711629dbd43050d11959d78ebd54535233c9604a29162b9b5a0c0053cfc13eadd7063dc876671ae0db53a40866f75213eec09f5228d995bca5b53f2b495c15a10c3f9c5000ffe13fdb448507807920227fe10801086f7ee"
    private static let realStereo60msOpusPacketHex =
        "ff03ac9d7b77e0d2ecfd1f9452bb49ab30125c715448c88c6d09724f62c2c0d9c1cf6db3d759c5d98a3a6b30ca02a514b4ec5a5ebd77234ee65874e4479116dfa4d0017e5d8ae885ecb1019dfaa9790618376c8acabda1d4f268767f4f43e09f13c0e2dda8d0e27a43a8532a0eb7e53e67e1b942323bd6f28b33286fe0c09c5768071517eeca936283f980d49f3382db98093a366bebf3f45eb711629dbd43050d11959d78ebd54535233c9604a29162b9b5a0c0053cfc13eadd7063dc876671ae0db53a40866f75213eec09f5228d995bca5b53f2b495c15a10c3f9c5000ffe13fdb448507807920227fe10801086f7eeac5a788253bd3424fb3be8aa3a58e4aa92708fe8fe59d1df53eec0ee78b9a20277921ad4e40aca2c32830d46c6827037fe1478ae63b9066d49d03abb27b974011541ab9fd61ce2919959d258db842d5be815f745b586a72594e59a8957921552ac147e32224a5c38bb2f250f89f2ccfee1821078f4c493218fec5d813ec1d2c48e49453656fb3e94e8a200771184474d6029437cd47fdf4887e27d1ec7f47b2a802f43361ad3c3707794f0b9f5f3eaca1b141911492ec2ba44baa9904342748eab45e4f3f48e5a107b520cbc4ad4db6763bab1976fd3c2f3bf1236fff01c13fc94d855557ab64e6000c677b2918deeacad2aabb7de2b941496220dfc9d38b2b96265712a02a013209c660b53d346ff82fdb7e1a1dd80f506a562a8cef844e2b4320b7815aeeb1bdfd02916639ca3213848aadbb87b50b2ca6b53754cba88a3b94135591e8067c95c395981385b81579568623a06467e3158bca8d8adc86f19ec62a24d14961be7001880fdd3a47ea426680e720bc6d91c82975c1dfcce2c98f2c4f57f1db14312e6b3511c5ca58227687feedf4829c27af94004d9e07cbaa832386fda2974abcf212e6e59a4cda2e6ae3f86d185e88b5ead97f3363b8a050e101087fd52e6df21897f98ffc01c25fdb490787af86cda22d7ce10831c63ee"

    // Real mono 20 ms 48 kHz 440 Hz sine-wave Opus packets (TOC=0xF8).
    private static let realMono20msOpusPacketsHex: [String] = [
        "f87b5e0950b78c08d0bbae9ae1d4b236d07785530f1d911b8df4e90425b9ac718cad4a9032af94eff20c5eceea216d03518f2ecba6c1aa989d9894f290993a95efea4ad372e26ee944d9d2f932b808899f96619ece18cf0208670a0af03099363b219ff02cb3cde27ee763a754ac9e4257f44ddca44f974ea2ae299287913bda19508f5d9505e75f78346f3501a9145bdd8eeefe28ea7535700b3c2d729594da16c25d43969d312e5d4396d334502b2f339aa620ccceda3ae7bb5accd10e7d344c5bd10e7d3c1a3e8e521f5bd52257f1faf8afe0eb3a0db07a45e5c3bb28e36721d0faea23b051e19840f871cd071cd5febdf653e4298cafd037fe0d4970723cb1a5854b46eb775c456fdadf25227763ed1645c92a6b79f410ce314d33339a4f91d232073a938646d197cf908257a1e5b8ccf5",
        "f8acaa00733d99347cc04d5f8c9b767567cfeb003572dba87898a50289377603119e381e1357d31e36cd2d5650b45b787da682287e5f6ad50db8d1a63d88714239d921c1b312f3135656c3e4ce5aa089d023b6166263dea173250f2c98ce26c31e43e746c7f83b1a6292afb60b308cf7c46af4b107a377ecd6b3644542d3d06aaedfb51e428c46deedbd82baa1489c604c93f8b54d00557cd9ebd35e97b3dd549668fe41ac82f063ce3cc1b7401d0f1a5713ee",
    ]

    private static func decodeHex(_ hex: String) -> Data {
        var data = Data()
        data.reserveCapacity(hex.count / 2)
        var idx = hex.startIndex
        while idx < hex.endIndex {
            let next = hex.index(idx, offsetBy: 2)
            data.append(UInt8(hex[idx..<next], radix: 16)!)
            idx = next
        }
        return data
    }

    private static func rms(of buffer: AVAudioPCMBuffer, channel: Int) -> Double {
        let count = Int(buffer.frameLength)
        guard count > 0, let channels = buffer.floatChannelData else { return 0 }
        let samples = channels[channel]
        var sumSq: Double = 0
        for i in 0..<count {
            let s = Double(samples[i])
            sumSq += s * s
        }
        return sqrt(sumSq / Double(count))
    }

    private static func zeroCrossings(of buffer: AVAudioPCMBuffer, channel: Int) -> Int {
        let count = Int(buffer.frameLength)
        guard count > 1, let channels = buffer.floatChannelData else { return 0 }
        let samples = channels[channel]
        var crossings = 0
        for i in 1..<count {
            if (samples[i - 1] < 0 && samples[i] >= 0) || (samples[i - 1] >= 0 && samples[i] < 0) {
                crossings += 1
            }
        }
        return crossings
    }

    // MARK: - Real Opus Decode Proof

    func testOpusAudioDecoderDecodesReal20msStereo440HzSinePackets() throws {
        let decoder = try OpusAudioDecoder(sampleRateHz: 48_000, channels: 2)
        let packets = Self.realStereo20msOpusPacketsHex.map(Self.decodeHex)

        // Packet 0 trims the initial 2.5 ms (120-sample) CELT algorithmic overlap on CoreAudio Opus.
        let pcm0 = try XCTUnwrap(decoder.decode(packets[0]))
        XCTAssertEqual(pcm0.format.channelCount, 2)
        XCTAssertEqual(pcm0.format.sampleRate, 48_000)
        XCTAssertEqual(pcm0.frameLength, 840)
        let rms0L = Self.rms(of: pcm0, channel: 0)
        let rms0R = Self.rms(of: pcm0, channel: 1)
        XCTAssertGreaterThan(rms0L, 0.05, "Packet 0 left channel RMS should exceed 0.05")
        XCTAssertGreaterThan(rms0R, 0.05, "Packet 0 right channel RMS should exceed 0.05")

        // Steady-state packets 1 and 2 MUST produce exact 20 ms = 960 frames @ 48 kHz with RMS > 0.05.
        for index in 1..<packets.count {
            let pcm = try XCTUnwrap(decoder.decode(packets[index]))
            XCTAssertEqual(pcm.frameLength, 960, "Packet \(index) must decode to exactly 960 frames (20 ms @ 48 kHz)")
            let rmsL = Self.rms(of: pcm, channel: 0)
            let rmsR = Self.rms(of: pcm, channel: 1)
            XCTAssertGreaterThan(rmsL, 0.05, "Packet \(index) left channel RMS should exceed 0.05, got \(rmsL)")
            XCTAssertGreaterThan(rmsR, 0.05, "Packet \(index) right channel RMS should exceed 0.05, got \(rmsR)")
            XCTAssertLessThan(rmsL, 1.0, "Packet \(index) left channel RMS must be finite non-clipped PCM")

            // A 440 Hz sine wave over 20 ms completes 8.8 cycles (~17-18 zero crossings).
            let crossings = Self.zeroCrossings(of: pcm, channel: 0)
            XCTAssertTrue((14...22).contains(crossings), "Expected ~17-18 zero crossings for 440 Hz / 20 ms, got \(crossings)")
        }
    }

    func testOpusAudioDecoderHandlesDynamicPacketDurationsAndReconfiguration() throws {
        let decoder = try OpusAudioDecoder(sampleRateHz: 48_000, channels: 2)
        let packets20 = Self.realStereo20msOpusPacketsHex.map(Self.decodeHex)

        // Prime with 20 ms packet 0 + steady-state 20 ms packet 1 (960 frames)
        _ = try XCTUnwrap(decoder.decode(packets20[0]))
        let pcm20 = try XCTUnwrap(decoder.decode(packets20[1]))
        XCTAssertEqual(pcm20.frameLength, 960)
        XCTAssertGreaterThan(Self.rms(of: pcm20, channel: 0), 0.05)

        // Same converter dynamically decodes 10 ms (480 frames), 40 ms (1920 frames), and 60 ms (2880 frames)
        let pcm10 = try XCTUnwrap(decoder.decode(Self.decodeHex(Self.realStereo10msOpusPacketHex)))
        XCTAssertEqual(pcm10.frameLength, 480)
        XCTAssertGreaterThan(Self.rms(of: pcm10, channel: 0), 0.05)

        let pcm40 = try XCTUnwrap(decoder.decode(Self.decodeHex(Self.realStereo40msOpusPacketHex)))
        XCTAssertEqual(pcm40.frameLength, 1920)
        XCTAssertGreaterThan(Self.rms(of: pcm40, channel: 0), 0.05)

        let pcm60 = try XCTUnwrap(decoder.decode(Self.decodeHex(Self.realStereo60msOpusPacketHex)))
        XCTAssertEqual(pcm60.frameLength, 2880)
        XCTAssertGreaterThan(Self.rms(of: pcm60, channel: 0), 0.05)

        // Automatic reconfiguration on mono AudioPacket (2 ch -> 1 ch)
        let monoPackets = Self.realMono20msOpusPacketsHex.map { hex in
            AudioPacket(sequence: 100, sampleRateHz: 48_000, channels: 1, codec: 1, payload: Self.decodeHex(hex))
        }
        _ = try XCTUnwrap(decoder.decode(monoPackets[0]))
        XCTAssertEqual(decoder.channels, 1)
        let pcmMono = try XCTUnwrap(decoder.decode(monoPackets[1]))
        XCTAssertEqual(pcmMono.format.channelCount, 1)
        XCTAssertEqual(pcmMono.frameLength, 960)
        XCTAssertGreaterThan(Self.rms(of: pcmMono, channel: 0), 0.05)

        // Automatic resampling when packet specifies non-native Opus rate (44.1 kHz stereo)
        let packet44k0 = AudioPacket(sequence: 200, sampleRateHz: 44_100, channels: 2, codec: 1, payload: packets20[0])
        let packet44k1 = AudioPacket(sequence: 201, sampleRateHz: 44_100, channels: 2, codec: 1, payload: packets20[1])
        _ = try XCTUnwrap(decoder.decode(packet44k0))
        XCTAssertEqual(decoder.sampleRateHz, 44_100)
        let pcm44k = try XCTUnwrap(decoder.decode(packet44k1))
        XCTAssertEqual(pcm44k.format.sampleRate, 44_100)
        XCTAssertEqual(pcm44k.frameLength, 882)
        XCTAssertGreaterThan(Self.rms(of: pcm44k, channel: 0), 0.05)
    }

    func testOpusAudioDecoderRejectsInvalidInputsCleanly() throws {
        XCTAssertThrowsError(try OpusAudioDecoder(sampleRateHz: 0, channels: 2)) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .invalidConfiguration(sampleRateHz: 0, channels: 2))
        }
        XCTAssertThrowsError(try OpusAudioDecoder(sampleRateHz: 48_000, channels: 0)) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .invalidConfiguration(sampleRateHz: 48_000, channels: 0))
        }
        XCTAssertThrowsError(try OpusAudioDecoder(sampleRateHz: 48_000, channels: 9)) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .invalidConfiguration(sampleRateHz: 48_000, channels: 9))
        }

        let decoder = try OpusAudioDecoder(sampleRateHz: 48_000, channels: 2)
        XCTAssertThrowsError(try decoder.decode(Data())) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .emptyPayload)
        }
        XCTAssertThrowsError(try decoder.decode(Data(repeating: 0xFC, count: 4097))) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .payloadTooLarge(4097))
        }

        let nonOpusPacket = AudioPacket(sequence: 1, sampleRateHz: 48_000, channels: 2, codec: 2, payload: Data([0xFC]))
        XCTAssertThrowsError(try decoder.decode(nonOpusPacket)) { error in
            XCTAssertEqual(error as? OpusAudioDecoderError, .unsupportedCodec(2))
        }

        // Malformed 1-byte c=3 Opus packet (missing frame count byte) should not crash.
        let corruptResult = try decoder.decode(Data([0xFF]))
        XCTAssertNil(corruptResult)
    }

    // MARK: - RemoteAudioPlayer Lifecycle, Mute State & Configuration Changes

    func testRemoteAudioPlayerMuteStateCleanPlaybackAndIdempotentStop() {
        let player = RemoteAudioPlayer(maxQueuedBuffers: 4)
        XCTAssertFalse(player.isMuted)
        XCTAssertFalse(player.isStopped)

        player.setMuted(true)
        XCTAssertTrue(player.isMuted)
        player.setMuted(false)
        XCTAssertFalse(player.isMuted)
        // Keep muted during automated test playback so speakers remain silent.
        player.setMuted(true)
        XCTAssertTrue(player.isMuted)

        let payloads = Self.realStereo20msOpusPacketsHex.map(Self.decodeHex)
        for (idx, payload) in payloads.enumerated() {
            player.enqueue(
                AudioPacket(
                    sequence: UInt64(idx + 1),
                    sampleRateHz: 48_000,
                    channels: 2,
                    codec: 1,
                    payload: payload
                )
            )
        }
        player.waitUntilIdleForTesting()
        XCTAssertEqual(player.decodedPacketCount, 3)

        // Simulate output device / Bluetooth route change and confirm recovery without crashing.
        player.simulateConfigurationChangeForTesting()
        player.enqueue(
            AudioPacket(
                sequence: 4,
                sampleRateHz: 48_000,
                channels: 2,
                codec: 1,
                payload: payloads[2]
            )
        )
        player.waitUntilIdleForTesting()
        XCTAssertEqual(player.decodedPacketCount, 4)

        // Enqueue a burst exceeding maxQueuedBuffers=4 to verify bounded low-latency dropping.
        for i in 0..<24 {
            player.enqueue(
                AudioPacket(
                    sequence: UInt64(10 + i),
                    sampleRateHz: 48_000,
                    channels: 2,
                    codec: 1,
                    payload: payloads[i % payloads.count]
                )
            )
        }
        player.waitUntilIdleForTesting()
        XCTAssertGreaterThan(player.droppedBufferCount, 0)

        // Stop is clean and idempotent.
        player.stop()
        player.stop()
        player.waitUntilIdleForTesting()
        XCTAssertTrue(player.isStopped)

        // Packets enqueued after stop() are ignored cleanly.
        let countAfterStop = player.decodedPacketCount
        player.enqueue(AudioPacket(sequence: 999, sampleRateHz: 48_000, channels: 2, codec: 1, payload: payloads[1]))
        player.waitUntilIdleForTesting()
        XCTAssertEqual(player.decodedPacketCount, countAfterStop)
    }

    // MARK: - End-to-End ViewerState QM2A Pipe Integration

    @MainActor
    func testViewerStateForwardsQM2AAudioOffMainActorTogglesMuteAndStopsOnEOF() async throws {
        let pipe = Pipe()
        let audioPlayer = RemoteAudioPlayer(maxQueuedBuffers: 6, initiallyMuted: true)
        let state = ViewerState(
            options: ViewerCliOptions(language: .en, hudVisible: false, enableInput: false),
            videoReadHandle: pipe.fileHandleForReading,
            audioPlayer: audioPlayer
        )
        defer {
            state.stopPipeReader()
            try? pipe.fileHandleForWriting.close()
        }

        XCTAssertTrue(state.audioMuted)
        XCTAssertTrue(audioPlayer.isMuted)

        state.toggleAudioMute()
        XCTAssertFalse(state.audioMuted)
        XCTAssertFalse(audioPlayer.isMuted)

        state.toggleAudioMute()
        XCTAssertTrue(state.audioMuted)
        XCTAssertTrue(audioPlayer.isMuted)

        let endedExpectation = expectation(description: "Pipe stream ended cleanly after QM2A + QM2E")
        let phaseObserver = state.$streamPhase.first(where: { $0 == .ended }).sink { _ in
            endedExpectation.fulfill()
        }
        defer { phaseObserver.cancel() }

        state.startPipeReader()

        let payloads = Self.realStereo20msOpusPacketsHex.map(Self.decodeHex)
        var audioWire = Data()
        for (idx, payload) in payloads.enumerated() {
            let pkt = AudioPacket(
                sequence: UInt64(idx + 1),
                sampleRateHz: 48_000,
                channels: 2,
                codec: 1,
                payload: payload
            )
            audioWire.append(try PipeMessageEncoder.encode(.audio(pkt)))
        }
        try pipe.fileHandleForWriting.write(contentsOf: audioWire)

        // Wait until the background reader forwards and decodes all 3 QM2A packets off MainActor.
        let deadline = Date().addingTimeInterval(2.0)
        while audioPlayer.decodedPacketCount < 3 && Date() < deadline {
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertEqual(audioPlayer.decodedPacketCount, 3)
        XCTAssertFalse(audioPlayer.isStopped)

        var tailWire = Data()
        let frame = VideoFramePacket(
            sequence: 1,
            width: 8,
            height: 8,
            captureToDecodeUs: 10,
            bgraData: Data(repeating: 255, count: 8 * 8 * 4)
        )
        tailWire.append(try PipeMessageEncoder.encode(.frame(frame)))
        tailWire.append(try PipeMessageEncoder.encode(.endOfStream))
        try pipe.fileHandleForWriting.write(contentsOf: tailWire)

        await fulfillment(of: [endedExpectation], timeout: 2.0)
        audioPlayer.waitUntilIdleForTesting()
        XCTAssertTrue(audioPlayer.isStopped)
    }

    @MainActor
    func testViewerSessionWindowControllerTogglesAudioMute() {
        let controller = ViewerSessionWindowController(options: ViewerCliOptions(language: .pl))
        defer { controller.cleanup() }
        XCTAssertFalse(controller.isAudioMuted)
        controller.toggleAudioMute()
        XCTAssertTrue(controller.isAudioMuted)
        controller.setAudioMuted(false)
        XCTAssertFalse(controller.isAudioMuted)
    }
}
