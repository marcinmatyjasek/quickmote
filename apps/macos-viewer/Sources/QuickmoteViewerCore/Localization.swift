import Foundation

/// Supported UI languages for the macOS Quickmote viewer.
public enum ViewerLanguage: String, Codable, CaseIterable, Equatable, Sendable {
    case en
    case pl

    /// Parses a language code case-insensitively (`en` or `pl`).
    public static func parse(_ raw: String) -> ViewerLanguage? {
        ViewerLanguage(rawValue: raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }
}

/// Complete localized UI strings for English and Polish viewer interfaces.
public struct LocalizedStrings: Equatable, Sendable {
    public let windowTitle: String
    public let waitingForVideoStream: String
    public let streamEnded: String
    public let streamError: String
    public let status: String
    public let resolution: String
    public let frameRate: String
    public let codec: String
    public let decoderBackend: String
    public let hardwareAcceleration: String
    public let yes: String
    public let no: String
    public let bitrate: String
    public let networkPath: String
    public let rtt: String
    public let droppedFrames: String
    public let captureLatency: String
    public let encodeLatency: String
    public let decodeLatency: String
    public let renderLatency: String
    public let renderedFrames: String
    public let diagnosticsTitle: String
    public let toggleDiagnosticsHint: String
    public let showDiagnostics: String
    public let hideDiagnostics: String
    public let close: String

    public init(
        windowTitle: String,
        waitingForVideoStream: String,
        streamEnded: String,
        streamError: String,
        status: String,
        resolution: String,
        frameRate: String,
        codec: String,
        decoderBackend: String,
        hardwareAcceleration: String,
        yes: String,
        no: String,
        bitrate: String,
        networkPath: String,
        rtt: String,
        droppedFrames: String,
        captureLatency: String,
        encodeLatency: String,
        decodeLatency: String,
        renderLatency: String,
        renderedFrames: String,
        diagnosticsTitle: String,
        toggleDiagnosticsHint: String,
        showDiagnostics: String,
        hideDiagnostics: String,
        close: String
    ) {
        self.windowTitle = windowTitle
        self.waitingForVideoStream = waitingForVideoStream
        self.streamEnded = streamEnded
        self.streamError = streamError
        self.status = status
        self.resolution = resolution
        self.frameRate = frameRate
        self.codec = codec
        self.decoderBackend = decoderBackend
        self.hardwareAcceleration = hardwareAcceleration
        self.yes = yes
        self.no = no
        self.bitrate = bitrate
        self.networkPath = networkPath
        self.rtt = rtt
        self.droppedFrames = droppedFrames
        self.captureLatency = captureLatency
        self.encodeLatency = encodeLatency
        self.decodeLatency = decodeLatency
        self.renderLatency = renderLatency
        self.renderedFrames = renderedFrames
        self.diagnosticsTitle = diagnosticsTitle
        self.toggleDiagnosticsHint = toggleDiagnosticsHint
        self.showDiagnostics = showDiagnostics
        self.hideDiagnostics = hideDiagnostics
        self.close = close
    }

    public func yesNo(_ value: Bool) -> String {
        value ? yes : no
    }

    public static func forLanguage(_ language: ViewerLanguage) -> LocalizedStrings {
        switch language {
        case .en:
            return english
        case .pl:
            return polish
        }
    }

    public static let english = LocalizedStrings(
        windowTitle: "Quickmote Viewer",
        waitingForVideoStream: "Waiting for video stream...",
        streamEnded: "Video stream ended",
        streamError: "Stream error",
        status: "Status",
        resolution: "Resolution",
        frameRate: "Frame rate (FPS)",
        codec: "Codec",
        decoderBackend: "Decoder",
        hardwareAcceleration: "Hardware acceleration",
        yes: "Yes",
        no: "No",
        bitrate: "Bitrate",
        networkPath: "Network path",
        rtt: "RTT",
        droppedFrames: "Dropped frames",
        captureLatency: "Capture latency (p50)",
        encodeLatency: "Encode latency (p50)",
        decodeLatency: "Decode latency (p50)",
        renderLatency: "Render latency (p50)",
        renderedFrames: "Rendered frames",
        diagnosticsTitle: "Diagnostics",
        toggleDiagnosticsHint: "Press D to toggle diagnostics",
        showDiagnostics: "Show Diagnostics (D)",
        hideDiagnostics: "Hide Diagnostics (D)",
        close: "Close"
    )

    public static let polish = LocalizedStrings(
        windowTitle: "Podgląd Quickmote",
        waitingForVideoStream: "Oczekiwanie na strumień wideo...",
        streamEnded: "Strumień wideo zakończony",
        streamError: "Błąd strumienia",
        status: "Status",
        resolution: "Rozdzielczość",
        frameRate: "Klatki na sekundę (FPS)",
        codec: "Kodek",
        decoderBackend: "Dekoder",
        hardwareAcceleration: "Akceleracja sprzętowa",
        yes: "Tak",
        no: "Nie",
        bitrate: "Przepływność",
        networkPath: "Ścieżka sieciowa",
        rtt: "RTT",
        droppedFrames: "Pominięte klatki",
        captureLatency: "Opóźnienie przechwytywania (p50)",
        encodeLatency: "Opóźnienie kodowania (p50)",
        decodeLatency: "Opóźnienie dekodowania (p50)",
        renderLatency: "Opóźnienie renderowania (p50)",
        renderedFrames: "Wyrenderowane klatki",
        diagnosticsTitle: "Diagnostyka",
        toggleDiagnosticsHint: "Naciśnij D, aby przełączyć diagnostykę",
        showDiagnostics: "Pokaż diagnostykę (D)",
        hideDiagnostics: "Ukryj diagnostykę (D)",
        close: "Zamknij"
    )
}
