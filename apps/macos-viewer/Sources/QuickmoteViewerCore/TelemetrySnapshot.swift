import Foundation

/// Diagnostics and telemetry snapshot received over `"QM2M"` JSON pipe packets.
public struct TelemetrySnapshot: Codable, Equatable, Sendable {
    public var width: Int?
    public var height: Int?
    public var fps: Double?
    public var codec: String?
    public var decoderBackend: String?
    public var hardwareAccelerated: Bool?
    public var bitrateKbps: Double?
    public var networkPath: String?
    public var rttMs: Double?
    public var droppedFrames: Int?
    public var captureP50Ms: Double?
    public var encodeP50Ms: Double?
    public var decodeP50Ms: Double?
    public var renderP50Ms: Double?
    public var statusText: String?
    public var inputEnabled: Bool?
    public var inputEventsSent: UInt64?
    public var clickToDisplayP50Ms: Double?
    public var encoderBackend: String?
    public var encoderHardwareAccelerated: Bool?
    public var queueWaitP50Ms: Double?
    public var networkDroppedFrames: UInt64?
    public var dependencyDroppedFrames: UInt64?
    public var renderSkippedFrames: UInt64?
    public var keyframeRequests: UInt64?
    public var qualityMode: String?
    public var contentMode: String?
    public var passthroughHandoff: Bool?
    public var frameIntervalP95Ms: Double?
    public var frameIntervalP99Ms: Double?
    public var stutterCount100Ms: UInt64?
    public var sourcePauseCount100Ms: UInt64?
    public var nackRequestsSent: UInt64?
    public var nackRecoveredFrames: UInt64?
    public var fecRecoveredFrames: UInt64?

    /// The Rust client counts source pauses as a subset of its delivery gaps.
    /// Never subtract source pauses from independently sampled local render counts.
    public var deliveryStallCount100Ms: UInt64? {
        guard let total = stutterCount100Ms, let source = sourcePauseCount100Ms, source <= total else {
            return nil
        }
        return total - source
    }

    public enum CodingKeys: String, CodingKey {
        case width
        case height
        case fps
        case codec
        case decoderBackend = "decoder_backend"
        case hardwareAccelerated = "hardware_accelerated"
        case bitrateKbps = "bitrate_kbps"
        case networkPath = "network_path"
        case rttMs = "rtt_ms"
        case droppedFrames = "dropped_frames"
        case captureP50Ms = "capture_p50_ms"
        case encodeP50Ms = "encode_p50_ms"
        case decodeP50Ms = "decode_p50_ms"
        case renderP50Ms = "render_p50_ms"
        case statusText = "status_text"
        case inputEnabled = "input_enabled"
        case inputEventsSent = "input_events_sent"
        case clickToDisplayP50Ms = "click_to_display_p50_ms"
        case encoderBackend = "encoder_backend"
        case encoderHardwareAccelerated = "encoder_hardware_accelerated"
        case queueWaitP50Ms = "queue_wait_p50_ms"
        case networkDroppedFrames = "network_dropped_frames"
        case dependencyDroppedFrames = "dependency_dropped_frames"
        case renderSkippedFrames = "render_skipped_frames"
        case keyframeRequests = "keyframe_requests"
        case qualityMode = "quality_mode"
        case contentMode = "content_mode"
        case passthroughHandoff = "passthrough_handoff"
        case frameIntervalP95Ms = "frame_interval_p95_ms"
        case frameIntervalP99Ms = "frame_interval_p99_ms"
        case stutterCount100Ms = "stutter_count_100ms"
        case sourcePauseCount100Ms = "source_pause_count_100ms"
        case nackRequestsSent = "nack_requests_sent"
        case nackRecoveredFrames = "nack_recovered_frames"
        case fecRecoveredFrames = "fec_recovered_frames"
    }

    public init(
        width: Int? = nil,
        height: Int? = nil,
        fps: Double? = nil,
        codec: String? = nil,
        decoderBackend: String? = nil,
        hardwareAccelerated: Bool? = nil,
        bitrateKbps: Double? = nil,
        networkPath: String? = nil,
        rttMs: Double? = nil,
        droppedFrames: Int? = nil,
        captureP50Ms: Double? = nil,
        encodeP50Ms: Double? = nil,
        decodeP50Ms: Double? = nil,
        renderP50Ms: Double? = nil,
        statusText: String? = nil,
        inputEnabled: Bool? = nil,
        inputEventsSent: UInt64? = nil,
        clickToDisplayP50Ms: Double? = nil,
        encoderBackend: String? = nil,
        encoderHardwareAccelerated: Bool? = nil,
        queueWaitP50Ms: Double? = nil,
        networkDroppedFrames: UInt64? = nil,
        dependencyDroppedFrames: UInt64? = nil,
        renderSkippedFrames: UInt64? = nil,
        keyframeRequests: UInt64? = nil,
        qualityMode: String? = nil,
        contentMode: String? = nil,
        passthroughHandoff: Bool? = nil,
        frameIntervalP95Ms: Double? = nil,
        frameIntervalP99Ms: Double? = nil,
        stutterCount100Ms: UInt64? = nil,
        sourcePauseCount100Ms: UInt64? = nil,
        nackRequestsSent: UInt64? = nil,
        nackRecoveredFrames: UInt64? = nil,
        fecRecoveredFrames: UInt64? = nil
    ) {
        self.width = width
        self.height = height
        self.fps = fps
        self.codec = codec
        self.decoderBackend = decoderBackend
        self.hardwareAccelerated = hardwareAccelerated
        self.bitrateKbps = bitrateKbps
        self.networkPath = networkPath
        self.rttMs = rttMs
        self.droppedFrames = droppedFrames
        self.captureP50Ms = captureP50Ms
        self.encodeP50Ms = encodeP50Ms
        self.decodeP50Ms = decodeP50Ms
        self.renderP50Ms = renderP50Ms
        self.statusText = statusText
        self.inputEnabled = inputEnabled
        self.inputEventsSent = inputEventsSent
        self.clickToDisplayP50Ms = clickToDisplayP50Ms
        self.encoderBackend = encoderBackend
        self.encoderHardwareAccelerated = encoderHardwareAccelerated
        self.queueWaitP50Ms = queueWaitP50Ms
        self.networkDroppedFrames = networkDroppedFrames
        self.dependencyDroppedFrames = dependencyDroppedFrames
        self.renderSkippedFrames = renderSkippedFrames
        self.keyframeRequests = keyframeRequests
        self.qualityMode = qualityMode
        self.contentMode = contentMode
        self.passthroughHandoff = passthroughHandoff
        self.frameIntervalP95Ms = frameIntervalP95Ms
        self.frameIntervalP99Ms = frameIntervalP99Ms
        self.stutterCount100Ms = stutterCount100Ms
        self.sourcePauseCount100Ms = sourcePauseCount100Ms
        self.nackRequestsSent = nackRequestsSent
        self.nackRecoveredFrames = nackRecoveredFrames
        self.fecRecoveredFrames = fecRecoveredFrames
    }
}
