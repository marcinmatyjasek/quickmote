import Foundation

/// Supported UI languages for the native Quickmote desktop app.
public enum AppLanguage: String, Codable, CaseIterable, Equatable, Sendable {
    case en
    case pl

    /// Parses a BCP-47 short language code (`en` or `pl`) case-insensitively.
    public static func parse(_ raw: String) -> AppLanguage? {
        AppLanguage(rawValue: raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }

    /// Short uppercase toggle label.
    public var shortLabel: String {
        switch self {
        case .en: return "EN"
        case .pl: return "PL"
        }
    }
}

/// Host cursor rendering mode passed to `quickmote-cli host --cursor`.
public enum CursorMode: String, Codable, CaseIterable, Equatable, Sendable {
    case local
    case embedded
}

/// Host input routing mode for macOS Seamless Apps passed to `quickmote-cli host --app-input-mode`.
public enum AppInputMode: String, Codable, CaseIterable, Equatable, Sendable {
    case background
    case foreground
}

/// Client keyboard translation mode passed to `quickmote-cli connect --input-mode`.
public enum InputMode: String, Codable, CaseIterable, Equatable, Sendable {
    case autoTranslate = "auto-translate"
    case physical
}

/// Host encoding quality profile passed to `quickmote-cli host --quality-profile`.
public enum QualityProfileChoice: String, Codable, CaseIterable, Equatable, Sendable {
    case auto
    case coding
    case balanced
    case ultraLowLatency = "ultra-low-latency"
    case maxQuality = "max-quality"
}

/// Host resolution scaling mode passed to `quickmote-cli host --resolution-scale`.
public enum ResolutionScaleChoice: String, Codable, CaseIterable, Equatable, Sendable {
    case auto
    case native
    case scale75 = "75"
    case scale50 = "50"
}

/// Per-device MVP permission flags (`view`, `control`, `clipboard`).
public struct PermissionSet: Codable, Equatable, Hashable, Sendable {
    public var view: Bool
    public var control: Bool
    public var clipboard: Bool

    public init(view: Bool, control: Bool, clipboard: Bool) {
        self.view = view
        self.control = control
        self.clipboard = clipboard
    }

    public static let mvpDefault = PermissionSet(view: true, control: true, clipboard: true)
    public static let viewOnly = PermissionSet(view: true, control: false, clipboard: false)
    public static let empty = PermissionSet(view: false, control: false, clipboard: false)

    /// Parses a comma-separated permission list returned by `quickmote-cli`.
    public static func parseCSV(_ csv: String?) -> PermissionSet {
        guard let raw = csv?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
            return .empty
        }
        var result = PermissionSet.empty
        for token in raw.split(separator: ",") {
            switch token.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
            case "view":
                result.view = true
            case "control":
                result.control = true
            case "clipboard":
                result.clipboard = true
            case "default", "mvp_default", "all":
                result = .mvpDefault
            case "none":
                result = .empty
            default:
                break
            }
        }
        return result
    }

    /// Active permission tokens in canonical CLI order.
    public var activeTokens: [String] {
        var tokens: [String] = []
        if view { tokens.append("view") }
        if control { tokens.append("control") }
        if clipboard { tokens.append("clipboard") }
        return tokens
    }

    /// Canonical comma-separated permission string accepted by `quickmote-cli`.
    public var csvString: String {
        let tokens = activeTokens
        return tokens.isEmpty ? "none" : tokens.joined(separator: ",")
    }
}

/// Device entry emitted by `quickmote-cli devices --json`.
public struct DeviceEntry: Codable, Equatable, Identifiable, Sendable {
    public var id: String { deviceId }
    public let deviceId: String
    public let name: String
    public let address: String?
    public let paired: Bool
    public let favorite: Bool
    public let online: Bool
    public let connectionType: String
    public let permissions: String?
    public let canConnect: Bool
    public let canWake: Bool

    public init(
        deviceId: String,
        name: String,
        address: String?,
        paired: Bool,
        favorite: Bool,
        online: Bool,
        connectionType: String,
        permissions: String?,
        canConnect: Bool,
        canWake: Bool
    ) {
        self.deviceId = deviceId
        self.name = name
        self.address = address
        self.paired = paired
        self.favorite = favorite
        self.online = online
        self.connectionType = connectionType
        self.permissions = permissions
        self.canConnect = canConnect
        self.canWake = canWake
    }

    /// Parsed permission checkboxes for UI display and editing.
    public var parsedPermissions: PermissionSet {
        PermissionSet.parseCSV(permissions)
    }

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case name
        case address
        case paired
        case favorite
        case online
        case connectionType = "connection_type"
        case permissions
        case canConnect = "can_connect"
        case canWake = "can_wake"
    }
}

/// Response emitted by `quickmote-cli devices --json`.
public struct DevicesListResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int
    public let command: String
    public let action: String
    public let count: Int
    public let devices: [DeviceEntry]

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case action
        case count
        case devices
    }
}

/// Sanitized Tailscale summary embedded in `status` and `diagnostics` JSON responses.
public struct TailscaleSummary: Codable, Equatable, Sendable {
    public let available: Bool
    public let status: String
    public let peerCount: Int
    public let onlinePeers: Int
    public let directPeers: Int
    public let relayedPeers: Int

    public init(
        available: Bool,
        status: String,
        peerCount: Int,
        onlinePeers: Int,
        directPeers: Int,
        relayedPeers: Int
    ) {
        self.available = available
        self.status = status
        self.peerCount = peerCount
        self.onlinePeers = onlinePeers
        self.directPeers = directPeers
        self.relayedPeers = relayedPeers
    }

    enum CodingKeys: String, CodingKey {
        case available
        case status
        case peerCount = "peer_count"
        case onlinePeers = "online_peers"
        case directPeers = "direct_peers"
        case relayedPeers = "relayed_peers"
    }
}

/// Response emitted by `quickmote-cli status --json`.
public struct StatusResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let command: String?
    public let deviceId: String?
    public let fingerprint: String?
    public let storageMode: String
    public let pairedDevicesActive: Int
    public let activeSessions: Int
    public let tailscale: TailscaleSummary

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case deviceId = "device_id"
        case fingerprint
        case storageMode = "storage_mode"
        case pairedDevicesActive = "paired_devices_active"
        case activeSessions = "active_sessions"
        case tailscale
    }
}

/// Response emitted by `quickmote-cli pair --name ... --addr ... --json`.
public struct PairGenerateResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let command: String?
    public let action: String?
    public let portable: Bool?
    public let hostDeviceId: String
    public let hostName: String
    public let hostFingerprint: String
    public let code: String
    public let qrUri: String
    public let ttlSecs: UInt64
    public let expiresAtSecs: UInt64

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case action
        case portable
        case hostDeviceId = "host_device_id"
        case hostName = "host_name"
        case hostFingerprint = "host_fingerprint"
        case code
        case qrUri = "qr_uri"
        case ttlSecs = "ttl_secs"
        case expiresAtSecs = "expires_at_secs"
    }
}

/// Response emitted by `quickmote-cli pair --accept-code ... --json`.
public struct PairAcceptResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let command: String?
    public let action: String?
    public let paired: Bool
    public let confirmationCode: String
    public let peerDeviceId: String
    public let peerName: String
    public let peerFingerprint: String
    public let permissions: String

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case action
        case paired
        case confirmationCode = "confirmation_code"
        case peerDeviceId = "peer_device_id"
        case peerName = "peer_name"
        case peerFingerprint = "peer_fingerprint"
        case permissions
    }
}

/// Response emitted by `quickmote-cli pair --remote ... --json`.
public struct PairRemoteResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let command: String?
    public let action: String?
    public let paired: Bool
    public let hostDeviceId: String
    public let hostName: String
    public let hostFingerprint: String
    public let address: String
    public let permissions: String

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case action
        case paired
        case hostDeviceId = "host_device_id"
        case hostName = "host_name"
        case hostFingerprint = "host_fingerprint"
        case address
        case permissions
    }
}

/// Response emitted by `quickmote-cli diagnostics --json`.
/// Supports both `encoder_capabilities`/`decoder_capabilities` (canonical Rust CLI output)
/// and `encoders`/`decoders` keys.
public struct DiagnosticsResponse: Codable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let command: String?
    public let platform: String
    public let tailscale: TailscaleSummary
    public let encoders: [String]
    public let decoders: [String]
    public let processRssMb: Double?
    public let binarySizeMb: Double
    public let pairedDevicesActive: Int

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case command
        case platform
        case tailscale
        case encoderCapabilities = "encoder_capabilities"
        case decoderCapabilities = "decoder_capabilities"
        case encoders
        case decoders
        case processRssMb = "process_rss_mb"
        case binarySizeMb = "binary_size_mb"
        case pairedDevicesActive = "paired_devices_active"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = try container.decodeIfPresent(Int.self, forKey: .schemaVersion)
        command = try container.decodeIfPresent(String.self, forKey: .command)
        platform = try container.decode(String.self, forKey: .platform)
        tailscale = try container.decode(TailscaleSummary.self, forKey: .tailscale)
        if let caps = try container.decodeIfPresent([String].self, forKey: .encoderCapabilities) {
            encoders = caps
        } else {
            encoders = try container.decodeIfPresent([String].self, forKey: .encoders) ?? []
        }
        if let caps = try container.decodeIfPresent([String].self, forKey: .decoderCapabilities) {
            decoders = caps
        } else {
            decoders = try container.decodeIfPresent([String].self, forKey: .decoders) ?? []
        }
        processRssMb = try container.decodeIfPresent(Double.self, forKey: .processRssMb)
        binarySizeMb = try container.decode(Double.self, forKey: .binarySizeMb)
        pairedDevicesActive = try container.decode(Int.self, forKey: .pairedDevicesActive)
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encodeIfPresent(schemaVersion, forKey: .schemaVersion)
        try container.encodeIfPresent(command, forKey: .command)
        try container.encode(platform, forKey: .platform)
        try container.encode(tailscale, forKey: .tailscale)
        try container.encode(encoders, forKey: .encoderCapabilities)
        try container.encode(decoders, forKey: .decoderCapabilities)
        try container.encode(processRssMb, forKey: .processRssMb)
        try container.encode(binarySizeMb, forKey: .binarySizeMb)
        try container.encode(pairedDevicesActive, forKey: .pairedDevicesActive)
    }
}

/// Validation errors returned when parsing a `quickmote://pair?...` URI.
public enum QrPairingUriError: Error, Equatable, LocalizedError, Sendable {
    case invalidScheme
    case malformedQueryPair(String)
    case missingField(String)

    public var errorDescription: String? {
        switch self {
        case .invalidScheme:
            return "QR pairing URI must start with quickmote://pair?"
        case .malformedQueryPair(let pair):
            return "Malformed query parameter in QR pairing URI: \(pair)"
        case .missingField(let field):
            return "Missing required parameter '\(field)' in QR pairing URI"
        }
    }
}

/// Parsed fields of a `quickmote://pair?host=...&fp=...&code=...&addr=...&name=...` URI.
public struct QrPairingUri: Equatable, Sendable {
    public let hostDeviceId: String
    public let hostName: String?
    public let fingerprint: String
    public let code: String
    public let address: String

    private static let schemePrefix = "quickmote://pair?"

    public static func parse(_ raw: String) throws -> QrPairingUri {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix(schemePrefix) else {
            throw QrPairingUriError.invalidScheme
        }
        let query = String(trimmed.dropFirst(schemePrefix.count))

        var hostDeviceId: String?
        var hostName: String?
        var fingerprint: String?
        var code: String?
        var address: String?

        for pair in query.split(separator: "&", omittingEmptySubsequences: true) {
            guard let eqIndex = pair.firstIndex(of: "=") else {
                throw QrPairingUriError.malformedQueryPair(String(pair))
            }
            let key = String(pair[..<eqIndex])
            let rawValue = String(pair[pair.index(after: eqIndex)...])
            let decoded = rawValue.removingPercentEncoding ?? rawValue
            let cleanValue = decoded.trimmingCharacters(in: .whitespacesAndNewlines)

            switch key {
            case "host":
                hostDeviceId = cleanValue
            case "name":
                hostName = cleanValue.isEmpty ? nil : cleanValue
            case "fp":
                fingerprint = cleanValue
            case "code":
                code = cleanValue
            case "addr":
                address = cleanValue
            default:
                break
            }
        }

        guard let host = hostDeviceId, !host.isEmpty else {
            throw QrPairingUriError.missingField("host")
        }
        guard let fp = fingerprint, !fp.isEmpty else {
            throw QrPairingUriError.missingField("fp")
        }
        guard let pairingCode = code, !pairingCode.isEmpty else {
            throw QrPairingUriError.missingField("code")
        }
        guard let addr = address, !addr.isEmpty else {
            throw QrPairingUriError.missingField("addr")
        }

        return QrPairingUri(
            hostDeviceId: host,
            hostName: hostName,
            fingerprint: fp,
            code: pairingCode,
            address: addr
        )
    }
}

/// Live runtime state of the background `quickmote-cli host --serve` child process.
public enum HostRuntimeState: Equatable, Sendable {
    case stopped
    case starting
    case listening(address: String, fingerprint: String)
    case clientConnected(address: String, fingerprint: String)
    case error(String)

    public var isRunning: Bool {
        switch self {
        case .starting, .listening, .clientConnected:
            return true
        case .stopped, .error:
            return false
        }
    }

    public var listeningAddress: String? {
        switch self {
        case .listening(let addr, _), .clientConnected(let addr, _):
            return addr
        default:
            return nil
        }
    }

    public var fingerprint: String? {
        switch self {
        case .listening(_, let fp), .clientConnected(_, let fp):
            return fp
        default:
            return nil
        }
    }
}

/// Structured event parsed from `QUICKMOTE_HOST_EVENT` stderr lines emitted by `quickmote-cli host --serve`.
public enum HostEvent: Equatable, Sendable {
    case ready(port: UInt16, fingerprint: String)
    case connected
    case disconnected
    case rejected(reason: String)
    case paired(peer: String)
}

/// Only a local host rejection can request changes to this Mac's privacy settings.
public enum HostNotice: Equatable, Sendable {
    case message(String)
    case screenRecordingDenied

    public init(rejectionReason: String) {
        // The CLI wraps the capture helper's denial in a session error.
        let denial = "capture permission denied: screen recording permission is not granted"
        let reason = rejectionReason.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        self = reason.hasSuffix(denial) ? .screenRecordingDenied : .message(rejectionReason)
    }

    public func refreshed(from previous: MacPermissionsSnapshot, to current: MacPermissionsSnapshot) -> Self? {
        if self == .screenRecordingDenied && !previous.screenRecordingGranted && current.screenRecordingGranted {
            return nil
        }
        return self
    }
}

/// Persistent user preferences for the Quickmote macOS desktop application.
public struct AppSettings: Codable, Equatable, Sendable {
    public var language: AppLanguage
    public var hostPort: UInt16
    public var cursorMode: CursorMode
    public var appInputMode: AppInputMode
    public var inputMode: InputMode
    public var captureGestures = true
    public var shareAtLogin = false

    public func shouldStartSharing(registered: Bool, networkReady: Bool) -> Bool {
        shareAtLogin && registered && networkReady && !portableMode
    }

    public var portableMode: Bool
    public var rememberPairing: Bool
    public var allowLoopback: Bool
    public var hostFps: UInt32
    public var reconnectWindowSecs: UInt64
    public var qualityProfile: QualityProfileChoice
    public var resolutionScale: ResolutionScaleChoice
    public var maxBitrateKbps: UInt32?
    public var defaultDeviceAction: DevicePrimaryAction
    public var startupTab: AppStartupTab
    public var enableCornerDwell: Bool
    public var preferredScaleMode: ViewerScaleMode
    public var gameModeEnabled: Bool
    public var pinnedAppKeys: [String]
    public var hiddenAppKeys: [String]
    public var workspaces: [WorkspaceSummary]

    public init(
        language: AppLanguage = .en,
        hostPort: UInt16 = 4433,
        cursorMode: CursorMode = .local,
        appInputMode: AppInputMode = .background,
        inputMode: InputMode = .autoTranslate,
        portableMode: Bool = false,
        rememberPairing: Bool = false,
        allowLoopback: Bool = false,
        hostFps: UInt32 = 60,
        reconnectWindowSecs: UInt64 = 120,
        qualityProfile: QualityProfileChoice = .auto,
        resolutionScale: ResolutionScaleChoice = .auto,
        maxBitrateKbps: UInt32? = nil,
        defaultDeviceAction: DevicePrimaryAction = .desktop,
        startupTab: AppStartupTab = .devices,
        enableCornerDwell: Bool = false,
        preferredScaleMode: ViewerScaleMode = .fit,
        gameModeEnabled: Bool = false,
        pinnedAppKeys: [String] = [],
        hiddenAppKeys: [String] = [],
        workspaces: [WorkspaceSummary] = []
    ) {
        self.language = language
        self.hostPort = hostPort
        self.cursorMode = cursorMode
        self.appInputMode = appInputMode
        self.inputMode = inputMode
        self.portableMode = portableMode
        self.rememberPairing = rememberPairing
        self.allowLoopback = allowLoopback
        self.hostFps = hostFps
        self.reconnectWindowSecs = reconnectWindowSecs
        self.qualityProfile = qualityProfile
        self.resolutionScale = resolutionScale
        self.maxBitrateKbps = maxBitrateKbps
        self.defaultDeviceAction = defaultDeviceAction
        self.startupTab = startupTab
        self.enableCornerDwell = enableCornerDwell
        self.preferredScaleMode = preferredScaleMode
        self.gameModeEnabled = gameModeEnabled
        self.pinnedAppKeys = pinnedAppKeys
        self.hiddenAppKeys = hiddenAppKeys
        self.workspaces = workspaces
    }

    enum CodingKeys: String, CodingKey {
        case language
        case hostPort
        case cursorMode
        case appInputMode
        case inputMode
        case captureGestures
        case shareAtLogin
        case portableMode
        case rememberPairing
        case allowLoopback
        case hostFps
        case reconnectWindowSecs
        case qualityProfile
        case resolutionScale
        case maxBitrateKbps
        case defaultDeviceAction
        case startupTab
        case enableCornerDwell
        case preferredScaleMode
        case gameModeEnabled
        case pinnedAppKeys
        case hiddenAppKeys
        case workspaces
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        language = try container.decodeIfPresent(AppLanguage.self, forKey: .language) ?? .en
        hostPort = try container.decodeIfPresent(UInt16.self, forKey: .hostPort) ?? 4433
        cursorMode = try container.decodeIfPresent(CursorMode.self, forKey: .cursorMode) ?? .local
        appInputMode = try container.decodeIfPresent(AppInputMode.self, forKey: .appInputMode) ?? .background
        inputMode = try container.decodeIfPresent(InputMode.self, forKey: .inputMode) ?? .autoTranslate
        captureGestures = try container.decodeIfPresent(Bool.self, forKey: .captureGestures) ?? true
        shareAtLogin = try container.decodeIfPresent(Bool.self, forKey: .shareAtLogin) ?? false
        portableMode = try container.decodeIfPresent(Bool.self, forKey: .portableMode) ?? false
        rememberPairing = try container.decodeIfPresent(Bool.self, forKey: .rememberPairing) ?? false
        allowLoopback = try container.decodeIfPresent(Bool.self, forKey: .allowLoopback) ?? false
        hostFps = try container.decodeIfPresent(UInt32.self, forKey: .hostFps) ?? 60
        reconnectWindowSecs = try container.decodeIfPresent(UInt64.self, forKey: .reconnectWindowSecs) ?? 120
        qualityProfile = try container.decodeIfPresent(QualityProfileChoice.self, forKey: .qualityProfile) ?? .auto
        resolutionScale = try container.decodeIfPresent(ResolutionScaleChoice.self, forKey: .resolutionScale) ?? .auto
        maxBitrateKbps = try container.decodeIfPresent(UInt32.self, forKey: .maxBitrateKbps)
        defaultDeviceAction = try container.decodeIfPresent(DevicePrimaryAction.self, forKey: .defaultDeviceAction) ?? .desktop
        startupTab = try container.decodeIfPresent(AppStartupTab.self, forKey: .startupTab) ?? .devices
        enableCornerDwell = try container.decodeIfPresent(Bool.self, forKey: .enableCornerDwell) ?? false
        preferredScaleMode = try container.decodeIfPresent(ViewerScaleMode.self, forKey: .preferredScaleMode) ?? .fit
        gameModeEnabled = try container.decodeIfPresent(Bool.self, forKey: .gameModeEnabled) ?? false
        pinnedAppKeys = try container.decodeIfPresent([String].self, forKey: .pinnedAppKeys) ?? []
        hiddenAppKeys = try container.decodeIfPresent([String].self, forKey: .hiddenAppKeys) ?? []
        workspaces = try container.decodeIfPresent([WorkspaceSummary].self, forKey: .workspaces) ?? []
    }

    private static let defaultsKey = "io.quickmote.app.settings.v1"

    public static func load(from defaults: UserDefaults = .standard) -> AppSettings {
        guard let data = defaults.data(forKey: defaultsKey),
              let decoded = try? JSONDecoder().decode(AppSettings.self, from: data)
        else {
            return AppSettings(language: AppLanguage.preferred(Locale.preferredLanguages.first ?? "en"))
        }
        return decoded
    }

    public func save(to defaults: UserDefaults = .standard) {
        if let data = try? JSONEncoder().encode(self) {
            defaults.set(data, forKey: Self.defaultsKey)
        }
    }
}

/// Parsed command-line launch flags for the `Quickmote` macOS desktop app.
public struct AppCliOptions: Equatable, Sendable {
    public let selfTest: Bool
    public let language: AppLanguage?
    public let showHelp: Bool

    public init(selfTest: Bool = false, language: AppLanguage? = nil, showHelp: Bool = false) {
        self.selfTest = selfTest
        self.language = language
        self.showHelp = showHelp
    }

    public enum ParseError: Error, Equatable, LocalizedError {
        case missingValue(String)
        case invalidLanguage(String)
        case unknownArgument(String)

        public var errorDescription: String? {
            switch self {
            case .missingValue(let flag):
                return "Missing value for option \(flag)"
            case .invalidLanguage(let val):
                return "Unsupported language '\(val)' (expected en or pl)"
            case .unknownArgument(let arg):
                return "Unrecognized argument '\(arg)'"
            }
        }
    }

    public static let usageText = """
    Quickmote - Native macOS remote desktop manager

    USAGE:
        Quickmote [OPTIONS]

    OPTIONS:
        --lang <en|pl>   Initial UI language (default: saved preference or en)
        --self-test      Run offline Core self-test and exit
        -h, --help       Print this help message and exit
    """

    public static func parse(_ args: [String]) throws -> AppCliOptions {
        var selfTest = false
        var language: AppLanguage?
        var showHelp = false

        var index = 0
        while index < args.count {
            let arg = args[index]
            switch arg {
            case "--self-test":
                selfTest = true
            case "-h", "--help":
                showHelp = true
            case "--lang":
                let nextIndex = index + 1
                guard nextIndex < args.count else {
                    throw ParseError.missingValue("--lang")
                }
                let raw = args[nextIndex]
                guard let parsed = AppLanguage.parse(raw) else {
                    throw ParseError.invalidLanguage(raw)
                }
                language = parsed
                index = nextIndex
            default:
                // Ignore macOS LaunchServices process serial number (-psn_*) and Apple flags.
                if arg.hasPrefix("-psn_") || arg == "-NSDocumentRevisionsDebugMode" {
                    if arg == "-NSDocumentRevisionsDebugMode", index + 1 < args.count {
                        index += 1
                    }
                } else {
                    throw ParseError.unknownArgument(arg)
                }
            }
            index += 1
        }

        return AppCliOptions(selfTest: selfTest, language: language, showHelp: showHelp)
    }
}

/// System Settings deep-link URLs for macOS Privacy & Security panes required by Quickmote.
public enum MacPermissionSettingsURL {
    public static let accessibility =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
    public static let inputMonitoring =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
    public static let screenRecording =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
}

/// Snapshot of macOS TCC privacy permissions relevant to exclusive trackpad gesture interception
/// and macOS host sharing.
public struct MacPermissionsSnapshot: Equatable, Sendable {
    public let accessibilityGranted: Bool
    public let inputMonitoringGranted: Bool
    public let screenRecordingGranted: Bool

    public init(
        accessibilityGranted: Bool,
        inputMonitoringGranted: Bool,
        screenRecordingGranted: Bool
    ) {
        self.accessibilityGranted = accessibilityGranted
        self.inputMonitoringGranted = inputMonitoringGranted
        self.screenRecordingGranted = screenRecordingGranted
    }

    public static let unknown = MacPermissionsSnapshot(
        accessibilityGranted: false,
        inputMonitoringGranted: false,
        screenRecordingGranted: false
    )

    /// Blocking macOS Mission Control / Spaces gestures while controlling a remote desktop requires
    /// an active `CGEventTap`, which needs Accessibility permission.
    public var gestureBlockingReady: Bool {
        accessibilityGranted
    }

    /// Indicates whether the app should prompt the user to grant Accessibility so macOS and remote
    /// gestures do not fire simultaneously.
    public var needsGesturePermissionBanner: Bool {
        !accessibilityGranted
    }
}

/// Pure classifier deciding whether a `Quickmote` invocation should run the embedded native viewer
/// (sharing `Quickmote.app`'s `io.quickmote.app` macOS TCC permissions) or the desktop dashboard.
public enum AppLaunchMode {
    private static let viewerOnlyFlags: Set<String> = [
        "--viewer",
        "--title",
        "--hud",
        "--enable-input",
        "--input-mode",
        "--touchpad-passthrough",
        "--show-local-cursor",
        "--app-window",
        "--device-badge",
        "--corner-dwell",
        "--game-mode",
    ]

    /// Returns `true` when `arguments` (excluding `argv[0]`) contain any viewer-specific CLI flag.
    public static func isViewerInvocation(_ arguments: [String]) -> Bool {
        for arg in arguments {
            let flag: String
            if arg.hasPrefix("--"), let eqIdx = arg.firstIndex(of: "=") {
                flag = String(arg[..<eqIdx])
            } else {
                flag = arg
            }
            if viewerOnlyFlags.contains(flag) {
                return true
            }
        }
        return false
    }

    /// Strips the optional `--viewer` selector so the remaining arguments parse directly with `ViewerCliOptions`.
    public static func viewerArguments(from arguments: [String]) -> [String] {
        arguments.filter { $0 != "--viewer" }
    }
}

/// Parses output from `tailscale ip -4`, rejecting non-IP messages such as macOS GUI-mode errors.
public enum TailscaleOutputParser {
    /// Returns the first valid dotted-quad IPv4 address found in `stdout`, if any.
    public static func firstIPv4(in stdout: String) -> String? {
        for rawLine in stdout.split(whereSeparator: \.isNewline) {
            let candidate = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            if isIPv4Address(candidate) {
                return candidate
            }
        }
        return nil
    }

    /// Returns `true` when `value` is a canonical dotted-quad IPv4 address (`0.0.0.0`–`255.255.255.255`).
    public static func isIPv4Address(_ value: String) -> Bool {
        let parts = value.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return false }
        for part in parts {
            guard !part.isEmpty, part.count <= 3 else { return false }
            guard part.allSatisfy({ $0 >= "0" && $0 <= "9" }) else { return false }
            if part.count > 1 && part.first == "0" { return false }
            guard UInt8(part) != nil else { return false }
        }
        return true
    }
}

/// Shared rules with the GTK device browser. A live session stays reachable
/// even if a subsequent discovery snapshot lists the peer as offline.
public struct DeviceGroups {
    public let favorites: [DeviceEntry]
    public let others: [DeviceEntry]
    public let filtering: Bool

    public init(devices: [DeviceEntry], query: String, onlineOnly: Bool, sessions: Set<String>) {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        filtering = onlineOnly || !needle.isEmpty
        let matches = devices.filter { device in
            if onlineOnly && !device.online && !sessions.contains(device.id) { return false }
            if needle.isEmpty { return true }
            return [device.name, device.deviceId, device.address, device.connectionType, device.permissions]
                .compactMap { $0 }.joined(separator: " ").lowercased().contains(needle)
        }
        favorites = matches.filter(\.favorite)
        others = matches.filter { !$0.favorite }
    }
}
