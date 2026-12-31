import Foundation

/// Pure argument builders for every `quickmote-cli` CLI subcommand orchestrated by Quickmote.
public enum CliCommandBuilder {
    public static func devicesList(
        search: String? = nil,
        favoritesOnly: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = ["devices"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        if let search, !search.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(contentsOf: ["--search", search])
        }
        if favoritesOnly {
            args.append("--favorites")
        }
        args.append("--json")
        return args
    }

    public static func devicesAdd(
        name: String,
        address: String,
        fingerprint: String,
        permissions: PermissionSet,
        favorite: Bool,
        configDir: String? = nil
    ) -> [String] {
        var args = ["devices"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: [
            "--add", name,
            "--addr", address,
            "--fingerprint", fingerprint,
            "--permissions", permissions.csvString,
        ])
        if favorite {
            args.append("--favorite")
        }
        args.append("--json")
        return args
    }

    public static func devicesSetPermissions(
        deviceId: String,
        permissions: PermissionSet,
        configDir: String? = nil
    ) -> [String] {
        var args = ["devices"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: ["--set-permissions", deviceId, permissions.csvString, "--json"])
        return args
    }

    public static func devicesSetFavorite(
        deviceId: String,
        favorite: Bool,
        configDir: String? = nil
    ) -> [String] {
        var args = ["devices"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: ["--favorite-set", deviceId, favorite ? "true" : "false", "--json"])
        return args
    }

    public static func devicesRevoke(
        deviceId: String,
        configDir: String? = nil
    ) -> [String] {
        var args = ["devices"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: ["--revoke", deviceId, "--json"])
        return args
    }

    public static func pairGenerate(
        hostName: String,
        address: String,
        ttlSecs: UInt64 = 300,
        requireApproval: Bool = false,
        portable: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = ["pair"]
        if requireApproval { args.append("--require-approval") }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: [
            "--name", hostName,
            "--addr", address,
            "--ttl-secs", String(ttlSecs),
        ])
        if portable {
            args.append("--portable")
        }
        args.append("--json")
        return args
    }

    public static func pairAccept(
        code: String,
        peerName: String,
        peerFingerprint: String,
        permissions: PermissionSet,
        configDir: String? = nil
    ) -> [String] {
        var args = ["pair"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: [
            "--accept-code", code,
            "--peer-name", peerName,
            "--peer-fingerprint", peerFingerprint,
            "--permissions", permissions.csvString,
            "--json",
        ])
        return args
    }

    /// Normalizes a remote host address, appending `:<defaultPort>` when no port is present
    /// and wrapping bare IPv6 addresses in brackets.
    public static func normalizeRemoteAddress(_ raw: String, defaultPort: UInt16 = 4433) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return trimmed }

        if trimmed.hasPrefix("[") {
            if trimmed.contains("]:") {
                return trimmed
            }
            if trimmed.hasSuffix("]") {
                return "\(trimmed):\(defaultPort)"
            }
            return trimmed
        }

        let colonCount = trimmed.filter { $0 == ":" }.count
        if colonCount == 0 {
            return "\(trimmed):\(defaultPort)"
        }
        if colonCount == 1 {
            return trimmed
        }
        // Bare IPv6 address (e.g. `::1`)
        return "[\(trimmed)]:\(defaultPort)"
    }

    public static func pairRemote(
        remoteAddress: String,
        code: String,
        clientName: String? = nil,
        peerName: String? = nil,
        expectedFingerprint: String? = nil,
        favorite: Bool = false,
        allowLoopback: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        let normalizedAddress = normalizeRemoteAddress(remoteAddress)
        let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)

        var args = ["pair"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append(contentsOf: [
            "--remote", normalizedAddress,
            "--code", trimmedCode,
        ])
        if let clientName {
            let trimmed = clientName.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                args.append(contentsOf: ["--name", trimmed])
            }
        }
        if let peerName {
            let trimmed = peerName.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                args.append(contentsOf: ["--peer-name", trimmed])
            }
        }
        if let expectedFingerprint {
            let trimmed = expectedFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                args.append(contentsOf: ["--fingerprint", trimmed])
            }
        }
        if favorite {
            args.append("--favorite")
        }
        let isLoopbackAddr = normalizedAddress.hasPrefix("127.0.0.1:")
            || normalizedAddress.hasPrefix("[::1]:")
        if allowLoopback || isLoopbackAddr {
            args.append("--allow-loopback")
        }
        args.append("--json")
        return args
    }

    public static func status(
        portable: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = ["status"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        if portable {
            args.append("--portable")
        }
        args.append("--json")
        return args
    }

    public static func diagnostics(configDir: String? = nil) -> [String] {
        var args = ["diagnostics"]
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }

    public static func hostServe(
        bindAddress: String,
        cursorMode: CursorMode,
        appInputMode: AppInputMode = .background,
        fps: UInt32 = 60,
        allowLoopback: Bool = false,
        configDir: String? = nil,
        width: UInt32? = nil,
        height: UInt32? = nil,
        bitrateKbps: UInt32? = nil,
        qualityProfile: QualityProfileChoice = .auto,
        resolutionScale: ResolutionScaleChoice = .auto
    ) -> [String] {
        var args = [
            "host",
            "--bind", bindAddress,
            "--require-trust",
            "--serve",
            "--source", "macos",
            "--input", "macos",
            "--encoder", "videotoolbox",
            "--cursor", cursorMode.rawValue,
            "--app-input-mode", appInputMode.rawValue,
            "--fps", String(fps),
        ]
        if let width, let height, width > 0, height > 0 {
            args.append(contentsOf: ["--width", String(width), "--height", String(height)])
        }
        if qualityProfile != .auto {
            args.append(contentsOf: ["--quality-profile", qualityProfile.rawValue])
        }
        if resolutionScale != .auto {
            args.append(contentsOf: ["--resolution-scale", resolutionScale.rawValue])
        }
        if let bitrateKbps, bitrateKbps > 0 {
            args.append(contentsOf: ["--bitrate-kbps", String(bitrateKbps)])
        }
        let isLoopbackAddr = bindAddress.hasPrefix("127.0.0.1:") || bindAddress.hasPrefix("[::1]:")
        if allowLoopback || isLoopbackAddr {
            args.append("--allow-loopback")
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        return args
    }

    public static func connect(
        target: String,
        viewerBin: String?,
        language: AppLanguage,
        inputMode: InputMode,
        reconnectWindowSecs: UInt64 = 120,
        portable: Bool = false,
        rememberPairing: Bool = false,
        allowLoopback: Bool = false,
        configDir: String? = nil,
        useStdioPipe: Bool = false,
        pairOnConnect: Bool = false,
        fingerprint: String? = nil,
        preferredWidth: Int? = nil,
        preferredHeight: Int? = nil
    ) -> [String] {
        var args = [
            "connect", target,
            "--render", useStdioPipe ? "stdio-pipe" : "macos-window",
        ]
        if !useStdioPipe, let viewerBin, !viewerBin.isEmpty {
            args.append(contentsOf: ["--viewer-bin", viewerBin])
        }
        args.append(contentsOf: [
            "--lang", language.rawValue,
            "--input-mode", inputMode.rawValue,
            "--reconnect-window-secs", String(reconnectWindowSecs),
        ])
        if portable {
            args.append("--portable")
        }
        if pairOnConnect { args.append("--pair-code-stdin") }
        if let fingerprint { args += ["--fingerprint", fingerprint] }
        if rememberPairing {
            args.append("--remember-pairing")
        }
        if allowLoopback {
            args.append("--allow-loopback")
        }
        if let preferredWidth, let preferredHeight, preferredWidth > 0, preferredHeight > 0 {
            args.append(contentsOf: [
                "--preferred-width", String(preferredWidth),
                "--preferred-height", String(preferredHeight),
            ])
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        return args
    }

    public static func disconnect(target: String?, configDir: String? = nil) -> [String] {
        var args = ["disconnect"]
        if let target, !target.isEmpty {
            args.append(target)
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }

    // MARK: - Seamless Apps & Guided Access CLI Builders

    public static func appsCatalog(
        target: String? = nil,
        allowLoopback: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = ["apps", "catalog"]
        if let target, !target.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(target.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if allowLoopback {
            args.append("--allow-loopback")
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }

    public static func appsLaunch(
        target: String,
        appId: String,
        render: String? = nil,
        lang: AppLanguage? = nil,
        inputMode: InputMode? = nil,
        allowLoopback: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = [
            "apps", "launch",
            target.trimmingCharacters(in: .whitespacesAndNewlines),
            "--app", appId.trimmingCharacters(in: .whitespacesAndNewlines),
        ]
        if let render, !render.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(contentsOf: ["--render", render.trimmingCharacters(in: .whitespacesAndNewlines)])
        }
        if let lang {
            args.append(contentsOf: ["--lang", lang.rawValue])
        }
        if let inputMode {
            args.append(contentsOf: ["--input-mode", inputMode.rawValue])
        }
        if allowLoopback {
            args.append("--allow-loopback")
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        if render == nil {
            args.append("--json")
        }
        return args
    }

    public static func appsWindows(
        target: String? = nil,
        allowLoopback: Bool = false,
        configDir: String? = nil
    ) -> [String] {
        var args = ["apps", "windows"]
        if let target, !target.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(target.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if allowLoopback {
            args.append("--allow-loopback")
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }

    public static func accessSetPreset(
        deviceId: String,
        preset: PermissionPresetChoice,
        allowedAppIds: [String] = [],
        configDir: String? = nil
    ) -> [String] {
        var args = [
            "access",
            "--device", deviceId.trimmingCharacters(in: .whitespacesAndNewlines),
            "--preset", preset.cliToken,
        ]
        for appId in allowedAppIds {
            let trimmed = appId.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                args.append(contentsOf: ["--allow-app", trimmed])
            }
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }

    public static func accessList(
        deviceId: String? = nil,
        configDir: String? = nil
    ) -> [String] {
        var args = ["access", "list"]
        if let deviceId, !deviceId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(contentsOf: ["--device", deviceId.trimmingCharacters(in: .whitespacesAndNewlines)])
        }
        if let configDir, !configDir.isEmpty {
            args.append(contentsOf: ["--config-dir", configDir])
        }
        args.append("--json")
        return args
    }
}

/// Parser for structured `QUICKMOTE_HOST_EVENT` stderr lines emitted by `quickmote-cli host --serve`.
public enum HostEventParser {
    private static let prefix = "QUICKMOTE_HOST_EVENT "

    public static func parse(line: String) -> HostEvent? {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix(prefix) else {
            return nil
        }
        let body = String(trimmed.dropFirst(prefix.count))
        if body == "connected" || body.hasPrefix("connected ") {
            return .connected
        }
        if body == "disconnected" {
            return .disconnected
        }
        if body.hasPrefix("rejected ") {
            let remainder = String(body.dropFirst("rejected ".count))
            if remainder.hasPrefix("reason=") {
                return .rejected(reason: String(remainder.dropFirst("reason=".count)))
            }
            return .rejected(reason: remainder)
        }
        if body.hasPrefix("paired ") {
            let remainder = String(body.dropFirst("paired ".count))
            let peer: String
            if remainder.hasPrefix("peer=") {
                peer = String(remainder.dropFirst("peer=".count)).trimmingCharacters(in: .whitespacesAndNewlines)
            } else {
                peer = remainder.trimmingCharacters(in: .whitespacesAndNewlines)
            }
            if !peer.isEmpty {
                return .paired(peer: peer)
            }
            return nil
        }
        if body.hasPrefix("ready ") {
            let parts = body.dropFirst("ready ".count).split(separator: " ")
            var port: UInt16?
            var fingerprint: String?
            for token in parts {
                if token.hasPrefix("port=") {
                    port = UInt16(token.dropFirst("port=".count))
                } else if token.hasPrefix("fingerprint=") {
                    fingerprint = String(token.dropFirst("fingerprint=".count))
                }
            }
            if let port, let fingerprint, !fingerprint.isEmpty {
                return .ready(port: port, fingerprint: fingerprint)
            }
        }
        return nil
    }
}

/// Negotiated client session capabilities emitted on stderr by `quickmote-cli connect --render stdio-pipe`.
public struct ClientNegotiatedEvent: Equatable, Sendable {
    public let inputEnabled: Bool
    public let touchpadPassthrough: Bool
    public let clientCursorEnabled: Bool
    public let appResizeEnabled: Bool

    public init(inputEnabled: Bool, touchpadPassthrough: Bool, clientCursorEnabled: Bool, appResizeEnabled: Bool = false) {
        self.inputEnabled = inputEnabled
        self.touchpadPassthrough = touchpadPassthrough
        self.clientCursorEnabled = clientCursorEnabled
        self.appResizeEnabled = appResizeEnabled
    }
}

/// Parser for structured `QUICKMOTE_CLIENT_EVENT` stderr lines emitted by `quickmote-cli connect`.
public enum ClientEventParser {
    public static func retryRemaining(line: String) -> UInt64? {
        let prefix = "QUICKMOTE_CLIENT_EVENT retry remaining_secs="
        guard line.hasPrefix(prefix) else { return nil }
        return UInt64(line.dropFirst(prefix.count))
    }

    private static let prefix = "QUICKMOTE_CLIENT_EVENT "

    public static func parse(line: String) -> ClientNegotiatedEvent? {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix(prefix) else {
            return nil
        }
        let body = String(trimmed.dropFirst(prefix.count))
        guard body.hasPrefix("negotiated ") else {
            return nil
        }
        let parts = body.dropFirst("negotiated ".count).split(separator: " ")
        var inputEnabled: Bool?
        var touchpadPassthrough: Bool?
        var clientCursorEnabled: Bool?
        for token in parts {
            if token.hasPrefix("input=") {
                inputEnabled = parseBool(String(token.dropFirst("input=".count)))
            } else if token.hasPrefix("touchpad=") {
                touchpadPassthrough = parseBool(String(token.dropFirst("touchpad=".count)))
            } else if token.hasPrefix("client_cursor=") {
                clientCursorEnabled = parseBool(String(token.dropFirst("client_cursor=".count)))
            }
        }
        guard let inputEnabled, let touchpadPassthrough, let clientCursorEnabled else {
            return nil
        }
        return ClientNegotiatedEvent(
            inputEnabled: inputEnabled,
            touchpadPassthrough: touchpadPassthrough,
            clientCursorEnabled: clientCursorEnabled,
            appResizeEnabled: parts.contains("app_resize=true")
        )
    }

    private static func parseBool(_ raw: String) -> Bool? {
        switch raw.lowercased() {
        case "true": return true
        case "false": return false
        default: return nil
        }
    }
}

/// Resolves executable paths for `quickmote-cli` and `QuickmoteViewer` following bundle -> release -> debug -> PATH order.
public struct BinaryPathResolver: Sendable {
    private let bundleExecutableDir: String?
    private let workingDirectory: String
    private let pathEnvironment: String?
    private let isExecutableFile: @Sendable (String) -> Bool

    public init(
        bundleExecutableDir: String? = Bundle.main.executableURL?.deletingLastPathComponent().path,
        workingDirectory: String = FileManager.default.currentDirectoryPath,
        pathEnvironment: String? = ProcessInfo.processInfo.environment["PATH"],
        isExecutableFile: @escaping @Sendable (String) -> Bool = { path in
            FileManager.default.isExecutableFile(atPath: path)
        }
    ) {
        self.bundleExecutableDir = bundleExecutableDir
        self.workingDirectory = workingDirectory
        self.pathEnvironment = pathEnvironment
        self.isExecutableFile = isExecutableFile
    }

    public func resolveQuickmoteCli() -> String? {
        resolveBinary(
            named: "quickmote-cli",
            repoRelativeCandidates: [
                "target/release/quickmote-cli",
                "target/debug/quickmote-cli",
            ]
        )
    }

    public func resolveViewerBinary() -> String? {
        resolveBinary(
            named: "QuickmoteViewer",
            repoRelativeCandidates: [
                "apps/macos-viewer/.build/release/QuickmoteViewer",
                "apps/macos-viewer/.build/debug/QuickmoteViewer",
                ".build/release/QuickmoteViewer",
                ".build/debug/QuickmoteViewer",
            ]
        )
    }

    /// When running from a packaged `.app` bundle (`.../Quickmote.app/Contents/MacOS/Quickmote`),
    /// returns the bundle's main executable so spawned viewer windows inherit `io.quickmote.app`'s
    /// exact macOS Accessibility & Input Monitoring TCC identity instead of an unbound helper binary.
    public func resolveBundledAppViewerBinary(bundleExecutablePath: String?) -> String? {
        guard let rawPath = bundleExecutablePath?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawPath.isEmpty
        else {
            return nil
        }
        let standardized = (rawPath as NSString).standardizingPath
        guard standardized.contains(".app/Contents/MacOS/"), isExecutableFile(standardized) else {
            return nil
        }
        return standardized
    }

    private func resolveBinary(named name: String, repoRelativeCandidates: [String]) -> String? {
        // 1. Sibling inside the .app bundle Contents/MacOS/ (or .build/<cfg>/ directory)
        if let dir = bundleExecutableDir, !dir.isEmpty {
            let candidate = (dir as NSString).appendingPathComponent(name)
            if isExecutableFile(candidate) {
                return candidate
            }
        }

        // 2. Repo-relative release/debug candidates walking up from workingDirectory and bundleExecutableDir
        let searchRoots = candidateAncestorDirectories()
        for rel in repoRelativeCandidates {
            for root in searchRoots {
                let candidate = (root as NSString).appendingPathComponent(rel)
                if isExecutableFile(candidate) {
                    return candidate
                }
            }
        }

        // 3. PATH lookup
        if let pathEnv = pathEnvironment {
            for dir in pathEnv.split(separator: ":") {
                let candidate = (String(dir) as NSString).appendingPathComponent(name)
                if isExecutableFile(candidate) {
                    return candidate
                }
            }
        }

        return nil
    }

    private func candidateAncestorDirectories() -> [String] {
        var roots: [String] = []
        var seen = Set<String>()

        func addAncestors(from start: String?) {
            guard var current = start, !current.isEmpty else { return }
            for _ in 0..<6 {
                let standardized = (current as NSString).standardizingPath
                if seen.insert(standardized).inserted {
                    roots.append(standardized)
                }
                let parent = (standardized as NSString).deletingLastPathComponent
                if parent == standardized || parent.isEmpty {
                    break
                }
                current = parent
            }
        }

        addAncestors(from: workingDirectory)
        addAncestors(from: bundleExecutableDir)
        return roots
    }
}
