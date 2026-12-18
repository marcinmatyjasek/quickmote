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
    public let inputControl: String
    public let inputActive: String
    public let inputReleased: String
    public let inputDisabled: String
    public let clickToDisplayLatency: String
    public let releaseCaptureHint: String
    public let captureKeyboard: String
    public let releaseKeyboard: String
    public let trackpadGesturesLabel: String
    public let gesturesExclusiveHid: String
    public let gesturesExclusiveSession: String
    public let gesturesSharedNeedsAccessibility: String
    public let gesturePermissionBannerText: String
    public let grantAccessibilityButton: String
    public let inputMonitoringButton: String
    public let encoderBackend: String
    public let queueWaitLatency: String
    public let passthroughHandoffNote: String
    public let connectionLabel: String
    public let connectionDirect: String
    public let connectionRelayed: String
    public let qualityModeLabel: String
    public let contentModeLabel: String
    public let presentFpsLabel: String
    public let frameIntervalLabel: String
    public let stutters100MsLabel: String
    public let droppedNetworkShort: String
    public let droppedDependencyShort: String
    public let droppedRenderSkipShort: String
    public let keyframeRequestsLabel: String
    public let recoveryNackFecLabel: String
    public let recoveryNackOkSentFecLabel: String
    public let sectionStream: String
    public let sectionPipeline: String
    public let sectionTransport: String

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
        close: String,
        inputControl: String,
        inputActive: String,
        inputReleased: String,
        inputDisabled: String,
        clickToDisplayLatency: String,
        releaseCaptureHint: String,
        captureKeyboard: String,
        releaseKeyboard: String,
        trackpadGesturesLabel: String,
        gesturesExclusiveHid: String,
        gesturesExclusiveSession: String,
        gesturesSharedNeedsAccessibility: String,
        gesturePermissionBannerText: String,
        grantAccessibilityButton: String,
        inputMonitoringButton: String,
        encoderBackend: String,
        queueWaitLatency: String,
        passthroughHandoffNote: String,
        connectionLabel: String,
        connectionDirect: String,
        connectionRelayed: String,
        qualityModeLabel: String,
        contentModeLabel: String,
        presentFpsLabel: String,
        frameIntervalLabel: String,
        stutters100MsLabel: String,
        droppedNetworkShort: String,
        droppedDependencyShort: String,
        droppedRenderSkipShort: String,
        keyframeRequestsLabel: String,
        recoveryNackFecLabel: String,
        recoveryNackOkSentFecLabel: String,
        sectionStream: String,
        sectionPipeline: String,
        sectionTransport: String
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
        self.inputControl = inputControl
        self.inputActive = inputActive
        self.inputReleased = inputReleased
        self.inputDisabled = inputDisabled
        self.clickToDisplayLatency = clickToDisplayLatency
        self.releaseCaptureHint = releaseCaptureHint
        self.captureKeyboard = captureKeyboard
        self.releaseKeyboard = releaseKeyboard
        self.trackpadGesturesLabel = trackpadGesturesLabel
        self.gesturesExclusiveHid = gesturesExclusiveHid
        self.gesturesExclusiveSession = gesturesExclusiveSession
        self.gesturesSharedNeedsAccessibility = gesturesSharedNeedsAccessibility
        self.gesturePermissionBannerText = gesturePermissionBannerText
        self.grantAccessibilityButton = grantAccessibilityButton
        self.inputMonitoringButton = inputMonitoringButton
        self.encoderBackend = encoderBackend
        self.queueWaitLatency = queueWaitLatency
        self.passthroughHandoffNote = passthroughHandoffNote
        self.connectionLabel = connectionLabel
        self.connectionDirect = connectionDirect
        self.connectionRelayed = connectionRelayed
        self.qualityModeLabel = qualityModeLabel
        self.contentModeLabel = contentModeLabel
        self.presentFpsLabel = presentFpsLabel
        self.frameIntervalLabel = frameIntervalLabel
        self.stutters100MsLabel = stutters100MsLabel
        self.droppedNetworkShort = droppedNetworkShort
        self.droppedDependencyShort = droppedDependencyShort
        self.droppedRenderSkipShort = droppedRenderSkipShort
        self.keyframeRequestsLabel = keyframeRequestsLabel
        self.recoveryNackFecLabel = recoveryNackFecLabel
        self.recoveryNackOkSentFecLabel = recoveryNackOkSentFecLabel
        self.sectionStream = sectionStream
        self.sectionPipeline = sectionPipeline
        self.sectionTransport = sectionTransport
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
        close: "Close",
        inputControl: "Input control",
        inputActive: "Active",
        inputReleased: "Released",
        inputDisabled: "Disabled (view-only)",
        clickToDisplayLatency: "Click-to-display (p50)",
        releaseCaptureHint: "Ctrl+Option+D: diagnostics · Ctrl+Option+Esc: release keyboard",
        captureKeyboard: "Capture Keyboard",
        releaseKeyboard: "Release Keyboard",
        trackpadGesturesLabel: "Trackpad gestures",
        gesturesExclusiveHid: "Exclusive (HID tap)",
        gesturesExclusiveSession: "Exclusive (Session tap)",
        gesturesSharedNeedsAccessibility: "Shared (grant Accessibility)",
        gesturePermissionBannerText: "macOS system gestures are not blocked yet. Grant Accessibility (and Input Monitoring) to Quickmote so trackpad gestures only act on the remote computer.",
        grantAccessibilityButton: "Grant Accessibility",
        inputMonitoringButton: "Input Monitoring",
        encoderBackend: "Encoder",
        queueWaitLatency: "Queue wait (p50)",
        passthroughHandoffNote: "pipe handoff",
        connectionLabel: "Connection",
        connectionDirect: "Direct",
        connectionRelayed: "DERP (Relayed)",
        qualityModeLabel: "Quality mode",
        contentModeLabel: "Content mode",
        presentFpsLabel: "Display FPS",
        frameIntervalLabel: "Frame interval (p95/p99)",
        stutters100MsLabel: "Stutters (>100 ms)",
        droppedNetworkShort: "net",
        droppedDependencyShort: "dep",
        droppedRenderSkipShort: "skip",
        keyframeRequestsLabel: "Keyframe requests",
        recoveryNackFecLabel: "Recovery (NACK / FEC)",
        recoveryNackOkSentFecLabel: "Recovery (NACK ok/sent / FEC)",
        sectionStream: "Stream",
        sectionPipeline: "Pipeline & Latency",
        sectionTransport: "Transport & Input"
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
        close: "Zamknij",
        inputControl: "Sterowanie wejściem",
        inputActive: "Aktywne",
        inputReleased: "Zwolnione",
        inputDisabled: "Wyłączone (tylko podgląd)",
        clickToDisplayLatency: "Opóźnienie klik→obraz (p50)",
        releaseCaptureHint: "Ctrl+Option+D: diagnostyka · Ctrl+Option+Esc: zwolnij klawiaturę",
        captureKeyboard: "Przechwyć klawiaturę",
        releaseKeyboard: "Zwolnij klawiaturę",
        trackpadGesturesLabel: "Gesty gładzika",
        gesturesExclusiveHid: "Wyłączne dla zdalnego (HID tap)",
        gesturesExclusiveSession: "Wyłączne dla zdalnego (Session tap)",
        gesturesSharedNeedsAccessibility: "Współdzielone (nadaj Dostępność)",
        gesturePermissionBannerText: "Gesty systemowe macOS nie są jeszcze blokowane. Nadaj Quickmote uprawnienie Dostępność (i Monitorowanie wprowadzania), aby gesty gładzika działały wyłącznie na zdalnym komputerze.",
        grantAccessibilityButton: "Nadaj Dostępność",
        inputMonitoringButton: "Monitorowanie wprowadzania",
        encoderBackend: "Enkoder",
        queueWaitLatency: "Kolejka (p50)",
        passthroughHandoffNote: "przekazanie potokiem",
        connectionLabel: "Połączenie",
        connectionDirect: "Bezpośrednie",
        connectionRelayed: "DERP (Przekaźnik)",
        qualityModeLabel: "Tryb jakości",
        contentModeLabel: "Tryb treści",
        presentFpsLabel: "FPS ekranu",
        frameIntervalLabel: "Interwał klatek (p95/p99)",
        stutters100MsLabel: "Zacięcia (>100 ms)",
        droppedNetworkShort: "sieć",
        droppedDependencyShort: "zal",
        droppedRenderSkipShort: "pominięte",
        keyframeRequestsLabel: "Żądania klatek kluczowych",
        recoveryNackFecLabel: "Odzyskiwanie (NACK / FEC)",
        recoveryNackOkSentFecLabel: "Odzyskiwanie (NACK ok/wysł / FEC)",
        sectionStream: "Strumień",
        sectionPipeline: "Potok i opóźnienia",
        sectionTransport: "Transport i wejście"
    )
}
