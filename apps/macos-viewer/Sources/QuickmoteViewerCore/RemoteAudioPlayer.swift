import AVFoundation
import AudioToolbox
import Dispatch
import Foundation

/// Errors thrown by `OpusAudioDecoder` during setup or packet decoding.
public enum OpusAudioDecoderError: Error, Equatable, CustomStringConvertible, Sendable {
    case unsupportedCodec(UInt8)
    case emptyPayload
    case payloadTooLarge(Int)
    case invalidConfiguration(sampleRateHz: UInt32, channels: UInt8)
    case converterCreationFailed(sampleRateHz: UInt32, channels: UInt8)
    case bufferAllocationFailed
    case decodeFailed(String)

    public var description: String {
        switch self {
        case .unsupportedCodec(let codec):
            return "Unsupported audio codec ID: \(codec) (expected Opus = \(PipeProtocolConstants.audioCodecOpus))"
        case .emptyPayload:
            return "Opus audio packet payload is empty"
        case .payloadTooLarge(let count):
            return "Opus audio packet payload (\(count) bytes) exceeds limit (\(PipeProtocolConstants.maxAudioPayloadBytes) bytes)"
        case .invalidConfiguration(let sampleRateHz, let channels):
            return "Invalid audio configuration: \(sampleRateHz) Hz, \(channels) ch"
        case .converterCreationFailed(let sampleRateHz, let channels):
            return "Failed to create Apple AVAudioConverter for Opus (\(sampleRateHz) Hz, \(channels) ch)"
        case .bufferAllocationFailed:
            return "Failed to allocate AVAudioPCMBuffer for Opus decode"
        case .decodeFailed(let reason):
            return "Opus audio decode failed: \(reason)"
        }
    }
}

/// Stateful native macOS Opus audio decoder backed by Apple's `AVAudioConverter` (`kAudioFormatOpus`).
///
/// Decodes raw RFC 6716 Opus packets (e.g., produced by GStreamer `opusenc` or `libopus`)
/// into non-interleaved 32-bit Float PCM buffers with dynamic per-packet frame duration support
/// (2.5 ms up to 120 ms = 5,760 samples @ 48 kHz).
///
/// Instances are not internally synchronized; confine calls to a single serial queue.
public final class OpusAudioDecoder {
    /// Sample rates natively accepted by CoreAudio's `kAudioFormatOpus` decoder without resampling.
    private static let nativeOpusSampleRates: Set<UInt32> = [8_000, 12_000, 16_000, 24_000, 48_000]

    /// Maximum RFC 6716 Opus packet duration is 120 ms (5,760 samples @ 48 kHz).
    private static let maxOpusPacketDurationSeconds: Double = 0.120

    public private(set) var sampleRateHz: UInt32
    public private(set) var channels: UInt8
    public private(set) var outputFormat: AVAudioFormat

    private var inputFormat: AVAudioFormat
    private var converter: AVAudioConverter
    private var compressedBuffer: AVAudioCompressedBuffer

    public init(sampleRateHz: UInt32 = 48_000, channels: UInt8 = 2) throws {
        let components = try Self.makeComponents(sampleRateHz: sampleRateHz, channels: channels)
        self.sampleRateHz = sampleRateHz
        self.channels = channels
        self.inputFormat = components.inputFormat
        self.outputFormat = components.outputFormat
        self.converter = components.converter
        self.compressedBuffer = components.compressedBuffer
    }

    /// Reconfigures the underlying `AVAudioConverter` for a new sample rate or channel count.
    public func reconfigure(sampleRateHz: UInt32, channels: UInt8) throws {
        if self.sampleRateHz == sampleRateHz && self.channels == channels {
            return
        }
        let components = try Self.makeComponents(sampleRateHz: sampleRateHz, channels: channels)
        self.sampleRateHz = sampleRateHz
        self.channels = channels
        self.inputFormat = components.inputFormat
        self.outputFormat = components.outputFormat
        self.converter = components.converter
        self.compressedBuffer = components.compressedBuffer
    }

    /// Resets internal decoder state without reallocating the converter.
    public func reset() {
        converter.reset()
    }

    /// Decodes a single raw Opus packet payload into a newly allocated Float32 `AVAudioPCMBuffer`.
    ///
    /// Returns `nil` if the converter produced 0 output frames without reporting an error.
    public func decode(_ payload: Data) throws -> AVAudioPCMBuffer? {
        guard !payload.isEmpty else {
            throw OpusAudioDecoderError.emptyPayload
        }
        guard payload.count <= Int(PipeProtocolConstants.maxAudioPayloadBytes) else {
            throw OpusAudioDecoderError.payloadTooLarge(payload.count)
        }

        compressedBuffer.packetCount = 1
        compressedBuffer.byteLength = UInt32(payload.count)
        payload.withUnsafeBytes { rawBuffer in
            if let src = rawBuffer.baseAddress {
                memcpy(compressedBuffer.data, src, payload.count)
            }
        }
        if let descriptions = compressedBuffer.packetDescriptions {
            descriptions[0] = AudioStreamPacketDescription(
                mStartOffset: 0,
                mVariableFramesInPacket: 0,
                mDataByteSize: UInt32(payload.count)
            )
        }

        let outputCapacity = AVAudioFrameCount(
            ceil(Double(sampleRateHz) * Self.maxOpusPacketDurationSeconds)
        ) + 256
        guard let pcmBuffer = AVAudioPCMBuffer(pcmFormat: outputFormat, frameCapacity: outputCapacity) else {
            throw OpusAudioDecoderError.bufferAllocationFailed
        }

        var suppliedPacket = false
        var conversionError: NSError?
        let status = converter.convert(to: pcmBuffer, error: &conversionError) { _, outStatus in
            if suppliedPacket {
                outStatus.pointee = .noDataNow
                return nil
            }
            suppliedPacket = true
            outStatus.pointee = .haveData
            return self.compressedBuffer
        }

        if status == .error {
            let reason = conversionError?.localizedDescription ?? "AVAudioConverter returned .error"
            throw OpusAudioDecoderError.decodeFailed(reason)
        }

        guard pcmBuffer.frameLength > 0 else {
            return nil
        }
        return pcmBuffer
    }

    /// Decodes a `QM2A` `AudioPacket`, validating `codec == Opus` and reconfiguring automatically
    /// if `sampleRateHz` or `channels` changed.
    public func decode(_ packet: AudioPacket) throws -> AVAudioPCMBuffer? {
        guard packet.codec == PipeProtocolConstants.audioCodecOpus else {
            throw OpusAudioDecoderError.unsupportedCodec(packet.codec)
        }
        if packet.sampleRateHz != sampleRateHz || packet.channels != channels {
            try reconfigure(sampleRateHz: packet.sampleRateHz, channels: packet.channels)
        }
        return try decode(packet.payload)
    }

    private struct ConverterComponents {
        let inputFormat: AVAudioFormat
        let outputFormat: AVAudioFormat
        let converter: AVAudioConverter
        let compressedBuffer: AVAudioCompressedBuffer
    }

    private static func makeComponents(sampleRateHz: UInt32, channels: UInt8) throws -> ConverterComponents {
        guard (PipeProtocolConstants.minAudioSampleRateHz...PipeProtocolConstants.maxAudioSampleRateHz)
            .contains(sampleRateHz),
            (PipeProtocolConstants.minAudioChannels...PipeProtocolConstants.maxAudioChannels)
                .contains(channels)
        else {
            throw OpusAudioDecoderError.invalidConfiguration(sampleRateHz: sampleRateHz, channels: channels)
        }

        // Opus bitstreams operate natively at 8/12/16/24/48 kHz; for any other valid output
        // rate (e.g. 44.1 kHz or 96 kHz), decode from 48 kHz and let AVAudioConverter resample.
        let inputSampleRate = nativeOpusSampleRates.contains(sampleRateHz)
            ? Double(sampleRateHz)
            : 48_000.0

        // Leave mFramesPerPacket = 0 so Apple's Opus converter accepts dynamic packet durations
        // (2.5 ms, 5 ms, 10 ms, 20 ms, 40 ms, 60 ms, up to 120 ms) on the same converter.
        var opusASBD = AudioStreamBasicDescription(
            mSampleRate: inputSampleRate,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 0,
            mBytesPerFrame: 0,
            mChannelsPerFrame: UInt32(channels),
            mBitsPerChannel: 0,
            mReserved: 0
        )

        let layout = channelLayout(for: channels)
        let inputFormat: AVAudioFormat?
        let outputFormat: AVAudioFormat?
        if let layout {
            inputFormat = AVAudioFormat(streamDescription: &opusASBD, channelLayout: layout)
            outputFormat = AVAudioFormat(
                commonFormat: .pcmFormatFloat32,
                sampleRate: Double(sampleRateHz),
                interleaved: false,
                channelLayout: layout
            )
        } else {
            inputFormat = AVAudioFormat(streamDescription: &opusASBD)
            outputFormat = AVAudioFormat(
                commonFormat: .pcmFormatFloat32,
                sampleRate: Double(sampleRateHz),
                channels: AVAudioChannelCount(channels),
                interleaved: false
            )
        }

        guard let inFmt = inputFormat,
              let outFmt = outputFormat,
              let converter = AVAudioConverter(from: inFmt, to: outFmt)
        else {
            throw OpusAudioDecoderError.converterCreationFailed(sampleRateHz: sampleRateHz, channels: channels)
        }

        let compressedBuffer = AVAudioCompressedBuffer(
            format: inFmt,
            packetCapacity: 1,
            maximumPacketSize: Int(PipeProtocolConstants.maxAudioPayloadBytes)
        )

        return ConverterComponents(
            inputFormat: inFmt,
            outputFormat: outFmt,
            converter: converter,
            compressedBuffer: compressedBuffer
        )
    }

    internal static func channelLayout(for channels: UInt8) -> AVAudioChannelLayout? {
        switch channels {
        case 1, 2:
            return nil
        case 3:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_MPEG_3_0_A)
        case 4:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_Quadraphonic)
        case 5:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_MPEG_5_0_A)
        case 6:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_MPEG_5_1_A)
        case 7:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_MPEG_6_1_A)
        case 8:
            return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_MPEG_7_1_A)
        default:
            return AVAudioChannelLayout(
                layoutTag: kAudioChannelLayoutTag_DiscreteInOrder | UInt32(channels)
            )
        }
    }
}

/// Low-latency, thread-safe macOS Opus audio player backed by `AVAudioEngine` + `AVAudioPlayerNode`.
///
/// - Confines all decoding and CoreAudio graph operations to a dedicated serial `DispatchQueue`
///   so neither the `QM2` pipe reader nor `@MainActor` ever blocks.
/// - Reconfigures automatically when stream sample rate or channel count changes.
/// - Bounds queued buffers (default 6 packets ≈ 120 ms at 20 ms/packet) so playback latency
///   never drifts under jitter or bursts.
/// - Handles `AVAudioEngineConfigurationChange` (Bluetooth headphones, output device switches)
///   and missing/headless audio output hardware gracefully without crashing.
public final class RemoteAudioPlayer: @unchecked Sendable {
    public static let defaultMaxQueuedBuffers = 6

    private let maxQueuedBuffers: Int
    private let stateLock = NSLock()
    private let audioQueue = DispatchQueue(
        label: "quickmote.viewer.remote-audio-player",
        qos: .userInteractive
    )

    // Protected by `stateLock`:
    private var _isMuted: Bool
    private var _isStopped: Bool = false
    private var pendingPackets: [AudioPacket] = []
    private var drainScheduled: Bool = false
    private var _droppedBufferCount: UInt64 = 0
    private var _decodedPacketCount: UInt64 = 0

    // Accessed exclusively on `audioQueue` (and cleaned up in `deinit`):
    private var decoder: OpusAudioDecoder?
    private var engine: AVAudioEngine?
    private var playerNode: AVAudioPlayerNode?
    private var configObserver: NSObjectProtocol?
    private var configuredSampleRateHz: UInt32 = 0
    private var configuredChannels: UInt8 = 0
    private var engineNeedsRebuild: Bool = true
    private var scheduledBufferCount: Int = 0
    private var generation: UInt64 = 0
    private var loggedEngineStartError: Bool = false

    public init(maxQueuedBuffers: Int = defaultMaxQueuedBuffers, initiallyMuted: Bool = false) {
        self.maxQueuedBuffers = max(1, maxQueuedBuffers)
        self._isMuted = initiallyMuted
    }

    deinit {
        if let observer = configObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        playerNode?.stop()
        engine?.stop()
    }

    /// Current mute state (`true` = silent output).
    public var isMuted: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return _isMuted
    }

    /// Whether `stop()` has been called on this player.
    public var isStopped: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return _isStopped
    }

    /// Number of decoded audio packets processed by this player.
    public var decodedPacketCount: UInt64 {
        stateLock.lock()
        defer { stateLock.unlock() }
        return _decodedPacketCount
    }

    /// Number of audio packets dropped to keep playback latency bounded.
    public var droppedBufferCount: UInt64 {
        stateLock.lock()
        defer { stateLock.unlock() }
        return _droppedBufferCount
    }

    /// Sets playback mute state (`playerNode.volume = muted ? 0 : 1`) without blocking the caller.
    public func setMuted(_ muted: Bool) {
        stateLock.lock()
        _isMuted = muted
        let stopped = _isStopped
        stateLock.unlock()

        guard !stopped else { return }
        audioQueue.async { [weak self] in
            guard let self else { return }
            self.playerNode?.volume = muted ? 0.0 : 1.0
        }
    }

    /// Enqueues an incoming `QM2A` packet for asynchronous decoding and playback.
    ///
    /// Safe to call from any thread (including the `QM2` stdin reader thread). Never blocks.
    public func enqueue(_ packet: AudioPacket) {
        let shouldSchedule: Bool
        stateLock.lock()
        if _isStopped {
            stateLock.unlock()
            return
        }
        if pendingPackets.count >= maxQueuedBuffers {
            // Drop oldest pending packet so audio stays real-time under burst delivery.
            let overflow = pendingPackets.count - maxQueuedBuffers + 1
            pendingPackets.removeFirst(overflow)
            _droppedBufferCount &+= UInt64(overflow)
        }
        pendingPackets.append(packet)
        shouldSchedule = !drainScheduled
        if shouldSchedule {
            drainScheduled = true
        }
        stateLock.unlock()

        if shouldSchedule {
            audioQueue.async { [weak self] in
                self?.drainPendingPackets()
            }
        }
    }

    /// Stops playback, tears down `AVAudioPlayerNode` and `AVAudioEngine`, and releases observers.
    ///
    /// Idempotent and safe to call from any thread (including `@MainActor` on window close or EOF).
    public func stop() {
        stateLock.lock()
        let alreadyStopped = _isStopped
        _isStopped = true
        pendingPackets.removeAll(keepingCapacity: false)
        drainScheduled = false
        stateLock.unlock()

        if alreadyStopped {
            return
        }

        // Capture `self` strongly here so teardown runs to completion on `audioQueue`
        // before deallocation, preventing any cross-thread race with `deinit`.
        audioQueue.async {
            self.teardownOnAudioQueue()
        }
    }

    /// Blocks until all work currently queued on `audioQueue` finishes (for deterministic unit tests).
    internal func waitUntilIdleForTesting() {
        audioQueue.sync {}
    }

    /// Simulates an `AVAudioEngineConfigurationChange` notification on `audioQueue` (for unit tests).
    internal func simulateConfigurationChangeForTesting() {
        audioQueue.async { [weak self] in
            self?.handleConfigurationChangeOnAudioQueue()
        }
    }

    // MARK: - Serial Audio Queue Implementation

    private func drainPendingPackets() {
        while true {
            let nextPacket: AudioPacket?
            stateLock.lock()
            if _isStopped {
                pendingPackets.removeAll(keepingCapacity: false)
                drainScheduled = false
                stateLock.unlock()
                return
            }
            if !pendingPackets.isEmpty {
                nextPacket = pendingPackets.removeFirst()
            } else {
                drainScheduled = false
                nextPacket = nil
            }
            stateLock.unlock()

            guard let packet = nextPacket else {
                return
            }
            processPacketOnAudioQueue(packet)
        }
    }

    private func processPacketOnAudioQueue(_ packet: AudioPacket) {
        guard !isStopped else { return }
        guard packet.codec == PipeProtocolConstants.audioCodecOpus else { return }

        let pcmBuffer: AVAudioPCMBuffer?
        do {
            let activeDecoder: OpusAudioDecoder
            if let existing = decoder {
                if existing.sampleRateHz != packet.sampleRateHz || existing.channels != packet.channels {
                    try existing.reconfigure(sampleRateHz: packet.sampleRateHz, channels: packet.channels)
                    engineNeedsRebuild = true
                }
                activeDecoder = existing
            } else {
                let created = try OpusAudioDecoder(
                    sampleRateHz: packet.sampleRateHz,
                    channels: packet.channels
                )
                decoder = created
                activeDecoder = created
                engineNeedsRebuild = true
            }
            pcmBuffer = try activeDecoder.decode(packet.payload)
        } catch {
            // Skip malformed packets without disrupting the audio session.
            return
        }

        guard let pcmBuffer, pcmBuffer.frameLength > 0 else { return }

        stateLock.lock()
        _decodedPacketCount &+= 1
        stateLock.unlock()

        guard ensureEngineRunningOnAudioQueue(
            format: pcmBuffer.format,
            sampleRateHz: packet.sampleRateHz,
            channels: packet.channels
        ), let playerNode else {
            return
        }

        // Enforce strict low-latency buffer cap (still decoded above so Opus predictor state stays intact).
        if scheduledBufferCount >= maxQueuedBuffers {
            stateLock.lock()
            _droppedBufferCount &+= 1
            stateLock.unlock()
            return
        }

        scheduledBufferCount += 1
        let activeGeneration = generation
        playerNode.scheduleBuffer(pcmBuffer, completionCallbackType: .dataConsumed) { [weak self] _ in
            guard let self else { return }
            self.audioQueue.async { [weak self] in
                guard let self, self.generation == activeGeneration else { return }
                if self.scheduledBufferCount > 0 {
                    self.scheduledBufferCount -= 1
                }
            }
        }
    }

    private func ensureEngineRunningOnAudioQueue(
        format: AVAudioFormat,
        sampleRateHz: UInt32,
        channels: UInt8
    ) -> Bool {
        guard !isStopped else { return false }

        let activeEngine: AVAudioEngine
        let activePlayer: AVAudioPlayerNode
        if let existingEngine = engine, let existingPlayer = playerNode {
            activeEngine = existingEngine
            activePlayer = existingPlayer
        } else {
            let newEngine = AVAudioEngine()
            let newPlayer = AVAudioPlayerNode()
            newEngine.attach(newPlayer)
            let observer = NotificationCenter.default.addObserver(
                forName: .AVAudioEngineConfigurationChange,
                object: newEngine,
                queue: nil
            ) { [weak self] _ in
                guard let self else { return }
                self.audioQueue.async { [weak self] in
                    self?.handleConfigurationChangeOnAudioQueue()
                }
            }
            engine = newEngine
            playerNode = newPlayer
            configObserver = observer
            engineNeedsRebuild = true
            activeEngine = newEngine
            activePlayer = newPlayer
        }

        // Gracefully no-op when no audio output hardware is available (e.g. headless CI/test runners).
        let hardwareFormat = activeEngine.outputNode.outputFormat(forBus: 0)
        guard hardwareFormat.sampleRate > 0, hardwareFormat.channelCount > 0 else {
            engineNeedsRebuild = true
            return false
        }

        let formatChanged = configuredSampleRateHz != sampleRateHz || configuredChannels != channels
        if engineNeedsRebuild || formatChanged || !activeEngine.isRunning {
            generation &+= 1
            scheduledBufferCount = 0
            activePlayer.stop()
            if activeEngine.isRunning {
                activeEngine.stop()
            }
            activeEngine.disconnectNodeOutput(activePlayer)
            activeEngine.connect(activePlayer, to: activeEngine.mainMixerNode, format: format)
            activeEngine.prepare()
            do {
                try activeEngine.start()
                loggedEngineStartError = false
            } catch {
                if !loggedEngineStartError {
                    loggedEngineStartError = true
                    fputs("WARN remote audio engine failed to start: \(error.localizedDescription)\n", stderr)
                }
                engineNeedsRebuild = true
                return false
            }
            configuredSampleRateHz = sampleRateHz
            configuredChannels = channels
            engineNeedsRebuild = false
        }

        activePlayer.volume = isMuted ? 0.0 : 1.0
        if !activePlayer.isPlaying {
            activePlayer.play()
        }
        return true
    }

    private func handleConfigurationChangeOnAudioQueue() {
        guard !isStopped else { return }
        generation &+= 1
        scheduledBufferCount = 0
        playerNode?.stop()
        if let engine, engine.isRunning {
            engine.stop()
        }
        engineNeedsRebuild = true
    }

    private func teardownOnAudioQueue() {
        generation &+= 1
        scheduledBufferCount = 0
        if let observer = configObserver {
            NotificationCenter.default.removeObserver(observer)
            configObserver = nil
        }
        playerNode?.stop()
        if let engine, engine.isRunning {
            engine.stop()
        }
        playerNode = nil
        engine = nil
        decoder = nil
        configuredSampleRateHz = 0
        configuredChannels = 0
        engineNeedsRebuild = true
    }
}
