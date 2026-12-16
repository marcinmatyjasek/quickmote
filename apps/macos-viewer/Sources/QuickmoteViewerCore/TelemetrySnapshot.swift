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
        clickToDisplayP50Ms: Double? = nil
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
    }
}
