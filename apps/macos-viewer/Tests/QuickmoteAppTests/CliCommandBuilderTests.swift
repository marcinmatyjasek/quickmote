import XCTest
@testable import QuickmoteAppCore

final class CliCommandBuilderTests: XCTestCase {
    private static let sampleTailscaleAddr = "\(100).\(64).20.30:4433"
    private static let sampleFingerprint = String(repeating: "cd", count: 32)

    func testDevicesCommandsBuildExactArguments() {
        XCTAssertEqual(
            CliCommandBuilder.devicesList(),
            ["devices", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesList(search: "ubuntu", favoritesOnly: true),
            ["devices", "--search", "ubuntu", "--favorites", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesAdd(
                name: "Linux Box",
                address: Self.sampleTailscaleAddr,
                fingerprint: Self.sampleFingerprint,
                permissions: .mvpDefault,
                favorite: true
            ),
            [
                "devices",
                "--add", "Linux Box",
                "--addr", Self.sampleTailscaleAddr,
                "--fingerprint", Self.sampleFingerprint,
                "--permissions", "view,control,clipboard",
                "--favorite",
                "--json",
            ]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesSetPermissions(deviceId: "dev-1", permissions: .viewOnly),
            ["devices", "--set-permissions", "dev-1", "view", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesSetFavorite(deviceId: "dev-1", favorite: true),
            ["devices", "--favorite-set", "dev-1", "true", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesSetFavorite(deviceId: "dev-1", favorite: false),
            ["devices", "--favorite-set", "dev-1", "false", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.devicesRevoke(deviceId: "dev-1"),
            ["devices", "--revoke", "dev-1", "--json"]
        )
    }

    func testPairStatusDiagnosticsDisconnectCommands() {
        XCTAssertEqual(
            CliCommandBuilder.pairGenerate(
                hostName: "Mac Studio",
                address: Self.sampleTailscaleAddr,
                ttlSecs: 300,
                portable: true
            ),
            [
                "pair",
                "--name", "Mac Studio",
                "--addr", Self.sampleTailscaleAddr,
                "--ttl-secs", "300",
                "--portable",
                "--json",
            ]
        )
        XCTAssertEqual(
            CliCommandBuilder.pairAccept(
                code: "ABCD-EFGH",
                peerName: "Ubuntu Laptop",
                peerFingerprint: Self.sampleFingerprint,
                permissions: .mvpDefault
            ),
            [
                "pair",
                "--accept-code", "ABCD-EFGH",
                "--peer-name", "Ubuntu Laptop",
                "--peer-fingerprint", Self.sampleFingerprint,
                "--permissions", "view,control,clipboard",
                "--json",
            ]
        )
        XCTAssertEqual(
            CliCommandBuilder.status(portable: false),
            ["status", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.status(portable: true),
            ["status", "--portable", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.diagnostics(),
            ["diagnostics", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.disconnect(target: "dev-1"),
            ["disconnect", "dev-1", "--json"]
        )
    }

    func testPairRemoteBuildsArgumentsNormalizesPortAndAutoAddsLoopback() {
        let bareTailscaleIp = "\(100).\(64).20.30"
        XCTAssertEqual(
            CliCommandBuilder.pairRemote(
                remoteAddress: bareTailscaleIp,
                code: "ABCD-2345",
                clientName: "MacBook Pro",
                peerName: "Ubuntu Workstation",
                expectedFingerprint: Self.sampleFingerprint,
                favorite: true,
                allowLoopback: false
            ),
            [
                "pair",
                "--remote", "\(bareTailscaleIp):4433",
                "--code", "ABCD-2345",
                "--name", "MacBook Pro",
                "--peer-name", "Ubuntu Workstation",
                "--fingerprint", Self.sampleFingerprint,
                "--favorite",
                "--json",
            ]
        )

        // Preserves explicit custom port and omits optional nil/empty flags
        XCTAssertEqual(
            CliCommandBuilder.pairRemote(
                remoteAddress: "\(bareTailscaleIp):5443",
                code: "WXYZ-6789",
                clientName: nil,
                peerName: "   ",
                expectedFingerprint: "",
                favorite: false,
                allowLoopback: false
            ),
            [
                "pair",
                "--remote", "\(bareTailscaleIp):5443",
                "--code", "WXYZ-6789",
                "--json",
            ]
        )

        // Auto-adds --allow-loopback for 127.0.0.1 (with or without port)
        let loopbackBare = CliCommandBuilder.pairRemote(
            remoteAddress: "127.0.0.1",
            code: "ABCD-2345",
            clientName: nil,
            peerName: nil,
            expectedFingerprint: nil,
            favorite: false,
            allowLoopback: false
        )
        XCTAssertEqual(
            loopbackBare,
            [
                "pair",
                "--remote", "127.0.0.1:4433",
                "--code", "ABCD-2345",
                "--allow-loopback",
                "--json",
            ]
        )

        // Auto-adds --allow-loopback and brackets/port for bare ::1
        let ipv6Loopback = CliCommandBuilder.pairRemote(
            remoteAddress: "::1",
            code: "ABCD-2345",
            clientName: nil,
            peerName: nil,
            expectedFingerprint: nil,
            favorite: false,
            allowLoopback: false
        )
        XCTAssertEqual(
            ipv6Loopback,
            [
                "pair",
                "--remote", "[::1]:4433",
                "--code", "ABCD-2345",
                "--allow-loopback",
                "--json",
            ]
        )

        // Explicit allowLoopback flag on non-loopback address
        let explicitLoopback = CliCommandBuilder.pairRemote(
            remoteAddress: Self.sampleTailscaleAddr,
            code: "ABCD-2345",
            clientName: nil,
            peerName: nil,
            expectedFingerprint: nil,
            favorite: false,
            allowLoopback: true
        )
        XCTAssertTrue(explicitLoopback.contains("--allow-loopback"))
    }

    func testHostServeAddsAllowLoopbackAutomaticallyForLoopbackBind() {
        let tailscaleArgs = CliCommandBuilder.hostServe(
            bindAddress: Self.sampleTailscaleAddr,
            cursorMode: .local,
            fps: 60,
            allowLoopback: false
        )
        XCTAssertEqual(
            tailscaleArgs,
            [
                "host",
                "--bind", Self.sampleTailscaleAddr,
                "--require-trust",
                "--serve",
                "--source", "macos",
                "--input", "macos",
                "--encoder", "videotoolbox",
                "--cursor", "local",
                "--app-input-mode", "background",
                "--fps", "60",
            ]
        )
        XCTAssertFalse(tailscaleArgs.contains("--width"))
        XCTAssertFalse(tailscaleArgs.contains("--height"))
        XCTAssertFalse(tailscaleArgs.contains("--bitrate-kbps"))
        XCTAssertFalse(tailscaleArgs.contains("--quality-profile"))
        XCTAssertFalse(tailscaleArgs.contains("--resolution-scale"))

        let foregroundArgs = CliCommandBuilder.hostServe(
            bindAddress: Self.sampleTailscaleAddr,
            cursorMode: .local,
            appInputMode: .foreground,
            fps: 60,
            allowLoopback: false
        )
        XCTAssertTrue(foregroundArgs.contains("--app-input-mode"))
        XCTAssertTrue(foregroundArgs.contains("foreground"))

        let customArgs = CliCommandBuilder.hostServe(
            bindAddress: Self.sampleTailscaleAddr,
            cursorMode: .local,
            fps: 60,
            allowLoopback: false,
            width: 3840,
            height: 1080,
            bitrateKbps: 36_000,
            qualityProfile: .coding,
            resolutionScale: .scale75
        )
        XCTAssertTrue(customArgs.contains("--width"))
        XCTAssertTrue(customArgs.contains("3840"))
        XCTAssertTrue(customArgs.contains("--height"))
        XCTAssertTrue(customArgs.contains("1080"))
        XCTAssertTrue(customArgs.contains("--quality-profile"))
        XCTAssertTrue(customArgs.contains("coding"))
        XCTAssertTrue(customArgs.contains("--resolution-scale"))
        XCTAssertTrue(customArgs.contains("75"))
        XCTAssertTrue(customArgs.contains("--bitrate-kbps"))
        XCTAssertTrue(customArgs.contains("36000"))

        let ultraLowLatencyNativeArgs = CliCommandBuilder.hostServe(
            bindAddress: Self.sampleTailscaleAddr,
            cursorMode: .local,
            fps: 60,
            allowLoopback: false,
            bitrateKbps: 18_000,
            qualityProfile: .ultraLowLatency,
            resolutionScale: .native
        )
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("--quality-profile"))
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("ultra-low-latency"))
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("--resolution-scale"))
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("native"))
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("--bitrate-kbps"))
        XCTAssertTrue(ultraLowLatencyNativeArgs.contains("18000"))

        let loopbackArgs = CliCommandBuilder.hostServe(
            bindAddress: "127.0.0.1:4433",
            cursorMode: .embedded,
            fps: 60,
            allowLoopback: false
        )
        XCTAssertTrue(loopbackArgs.contains("--allow-loopback"))
        XCTAssertTrue(loopbackArgs.contains("embedded"))
    }

    func testConnectBuildsExpectedArguments() {
        let args = CliCommandBuilder.connect(
            target: "qm-dev-001",
            viewerBin: "/opt/quickmote/QuickmoteViewer",
            language: .pl,
            inputMode: .physical,
            reconnectWindowSecs: 120,
            portable: true,
            rememberPairing: true,
            allowLoopback: true
        )
        XCTAssertEqual(
            args,
            [
                "connect", "qm-dev-001",
                "--render", "macos-window",
                "--viewer-bin", "/opt/quickmote/QuickmoteViewer",
                "--lang", "pl",
                "--input-mode", "physical",
                "--reconnect-window-secs", "120",
                "--portable",
                "--remember-pairing",
                "--allow-loopback",
            ]
        )
    }

    func testConnectPreferredDisplaySizeFlags() {
        let withSize = CliCommandBuilder.connect(
            target: "qm-dev-001",
            viewerBin: nil,
            language: .en,
            inputMode: .autoTranslate,
            useStdioPipe: true,
            preferredWidth: 2560,
            preferredHeight: 1600
        )
        XCTAssertEqual(
            withSize,
            [
                "connect", "qm-dev-001",
                "--render", "stdio-pipe",
                "--lang", "en",
                "--input-mode", "auto-translate",
                "--reconnect-window-secs", "120",
                "--preferred-width", "2560",
                "--preferred-height", "1600",
            ]
        )

        let invalidPairs: [(Int?, Int?)] = [
            (nil, nil),
            (0, 0),
            (0, 1080),
            (1920, 0),
            (-1920, 1080),
            (1920, -1080),
            (1920, nil),
            (nil, 1080),
        ]
        for (width, height) in invalidPairs {
            let omitted = CliCommandBuilder.connect(
                target: "qm-dev-001",
                viewerBin: nil,
                language: .en,
                inputMode: .autoTranslate,
                useStdioPipe: true,
                preferredWidth: width,
                preferredHeight: height
            )
            XCTAssertFalse(
                omitted.contains("--preferred-width"),
                "Expected --preferred-width to be omitted for (\(String(describing: width)), \(String(describing: height)))"
            )
            XCTAssertFalse(
                omitted.contains("--preferred-height"),
                "Expected --preferred-height to be omitted for (\(String(describing: width)), \(String(describing: height)))"
            )
        }
    }

    func testHostScreenRecordingDenialOffersRecoveryOnlyForLocalCapture() throws {
        let reason = "session ended: capture error: capture permission denied: Screen Recording permission is not granted"
        let event = try XCTUnwrap(HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT rejected reason=\(reason)"))
        guard case .rejected(let detail) = event else { return XCTFail("Expected a rejected host session") }
        let notice = HostNotice(rejectionReason: detail)
        XCTAssertEqual(notice, .screenRecordingDenied)
        XCTAssertNil(HostEventParser.parse(line: "Client session ended: \(reason)"))
        for other in ["permission_denied", "peer revoked by host", "capture permission denied: session locked",
                      "input error: permission_denied", "remote peer requires Screen Recording"] {
            XCTAssertEqual(HostNotice(rejectionReason: other), .message(other))
        }
        for language in AppLanguage.allCases {
            let strings = AppStrings.forLanguage(language)
            XCTAssertTrue(strings.hostScreenRecordingDenied.contains(strings.screenRecordingPermissionLabel))
            XCTAssertFalse(strings.openPrivacySettings.isEmpty)
            XCTAssertFalse(strings.showRunningApp.isEmpty)
        }
        XCTAssertNotEqual(AppStrings.english.hostScreenRecordingDenied, AppStrings.polish.hostScreenRecordingDenied)
    }

    func testHostScreenRecordingNoticeClearsOnGrantButPreservesOtherWarnings() {
        let denied = MacPermissionsSnapshot.unknown
        let accessibility = MacPermissionsSnapshot(
            accessibilityGranted: true, inputMonitoringGranted: true, screenRecordingGranted: false
        )
        let granted = MacPermissionsSnapshot(
            accessibilityGranted: true, inputMonitoringGranted: true, screenRecordingGranted: true
        )
        let notice = HostNotice.screenRecordingDenied
        XCTAssertEqual(notice.refreshed(from: denied, to: accessibility), notice)
        XCTAssertNil(notice.refreshed(from: accessibility, to: granted))
        // A helper denial can be real even when the parent already had access.
        XCTAssertEqual(notice.refreshed(from: granted, to: granted), notice)
        let other = HostNotice.message("peer revoked by host")
        XCTAssertEqual(other.refreshed(from: denied, to: granted), other)
    }

    func testHostEventParserParsesAllEventsAndIgnoresNoise() {
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT ready port=4433 fingerprint=aa:bb:cc"),
            .ready(port: 4433, fingerprint: "aa:bb:cc")
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT connected"),
            .connected
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT connected pipeline=direct-gst:nvenc-cuda codec=hevc resolution=5120x1440 hw=true"),
            .connected
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT disconnected"),
            .disconnected
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT rejected reason=peer revoked by host"),
            .rejected(reason: "peer revoked by host")
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT paired peer=MacBook Pro"),
            .paired(peer: "MacBook Pro")
        )
        XCTAssertEqual(
            HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT paired peer=ubuntu-laptop"),
            .paired(peer: "ubuntu-laptop")
        )
        XCTAssertNil(HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT paired peer="))
        XCTAssertNil(HostEventParser.parse(line: "ordinary stderr log message"))
        XCTAssertNil(HostEventParser.parse(line: ""))
    }

    func testBinaryPathResolverFollowsBundleReleaseDebugPathPriority() {
        let existingBundle: Set<String> = [
            "/Applications/Quickmote.app/Contents/MacOS/quickmote-cli",
            "/workspace/quickmote/target/release/quickmote-cli",
            "/usr/local/bin/quickmote-cli",
        ]
        let bundleResolver = BinaryPathResolver(
            bundleExecutableDir: "/Applications/Quickmote.app/Contents/MacOS",
            workingDirectory: "/workspace/quickmote",
            pathEnvironment: "/usr/local/bin:/usr/bin",
            isExecutableFile: { existingBundle.contains($0) }
        )
        XCTAssertEqual(
            bundleResolver.resolveQuickmoteCli(),
            "/Applications/Quickmote.app/Contents/MacOS/quickmote-cli"
        )

        let existingReleaseAndDebug: Set<String> = [
            "/workspace/quickmote/target/release/quickmote-cli",
            "/workspace/quickmote/target/debug/quickmote-cli",
        ]
        let repoResolver = BinaryPathResolver(
            bundleExecutableDir: nil,
            workingDirectory: "/workspace/quickmote/apps/macos-viewer",
            pathEnvironment: "/usr/bin",
            isExecutableFile: { existingReleaseAndDebug.contains($0) }
        )
        XCTAssertEqual(
            repoResolver.resolveQuickmoteCli(),
            "/workspace/quickmote/target/release/quickmote-cli"
        )

        let existingDebugOnly: Set<String> = [
            "/workspace/quickmote/target/debug/quickmote-cli",
            "/workspace/quickmote/apps/macos-viewer/.build/debug/QuickmoteViewer",
        ]
        let debugResolver = BinaryPathResolver(
            bundleExecutableDir: nil,
            workingDirectory: "/workspace/quickmote/apps/macos-viewer",
            pathEnvironment: "/usr/bin",
            isExecutableFile: { existingDebugOnly.contains($0) }
        )
        XCTAssertEqual(
            debugResolver.resolveQuickmoteCli(),
            "/workspace/quickmote/target/debug/quickmote-cli"
        )
        XCTAssertEqual(
            debugResolver.resolveViewerBinary(),
            "/workspace/quickmote/apps/macos-viewer/.build/debug/QuickmoteViewer"
        )

        let pathOnly: Set<String> = ["/opt/homebrew/bin/quickmote-cli"]
        let pathResolver = BinaryPathResolver(
            bundleExecutableDir: nil,
            workingDirectory: "/tmp",
            pathEnvironment: "/usr/bin:/opt/homebrew/bin",
            isExecutableFile: { pathOnly.contains($0) }
        )
        XCTAssertEqual(
            pathResolver.resolveQuickmoteCli(),
            "/opt/homebrew/bin/quickmote-cli"
        )
    }

    func testBundledAppViewerBinaryPrefersAppBundleExecutableForTccPermissions() {
        let appExe = "/Applications/Quickmote.app/Contents/MacOS/Quickmote"
        let siblingViewer = "/Applications/Quickmote.app/Contents/MacOS/QuickmoteViewer"
        let existing: Set<String> = [appExe, siblingViewer]

        let bundleResolver = BinaryPathResolver(
            bundleExecutableDir: "/Applications/Quickmote.app/Contents/MacOS",
            workingDirectory: "/",
            pathEnvironment: "/usr/bin",
            isExecutableFile: { existing.contains($0) }
        )
        XCTAssertEqual(
            bundleResolver.resolveBundledAppViewerBinary(bundleExecutablePath: appExe),
            appExe
        )

        // Outside an .app bundle (e.g. swift run Quickmote), return nil so caller uses QuickmoteViewer.
        let devExe = "/workspace/quickmote/apps/macos-viewer/.build/debug/Quickmote"
        let devResolver = BinaryPathResolver(
            bundleExecutableDir: "/workspace/quickmote/apps/macos-viewer/.build/debug",
            workingDirectory: "/workspace/quickmote",
            pathEnvironment: "/usr/bin",
            isExecutableFile: { $0 == devExe }
        )
        XCTAssertNil(devResolver.resolveBundledAppViewerBinary(bundleExecutablePath: devExe))
        XCTAssertNil(bundleResolver.resolveBundledAppViewerBinary(bundleExecutablePath: nil))
    }

    func testConnectStdioPipeModeAndClientEventParser() {
        let args = CliCommandBuilder.connect(
            target: "qm-linux-1",
            viewerBin: "/Applications/Quickmote.app/Contents/MacOS/Quickmote",
            language: .pl,
            inputMode: .autoTranslate,
            allowLoopback: false,
            useStdioPipe: true
        )
        XCTAssertEqual(
            args,
            [
                "connect", "qm-linux-1",
                "--render", "stdio-pipe",
                "--lang", "pl",
                "--input-mode", "auto-translate",
                "--reconnect-window-secs", "120",
            ]
        )
        XCTAssertFalse(args.contains("--viewer-bin"))

        XCTAssertEqual(
            ClientEventParser.parse(
                line: "QUICKMOTE_CLIENT_EVENT negotiated input=true touchpad=true client_cursor=true"
            ),
            ClientNegotiatedEvent(
                inputEnabled: true,
                touchpadPassthrough: true,
                clientCursorEnabled: true
            )
        )
        XCTAssertEqual(
            ClientEventParser.parse(
                line: "QUICKMOTE_CLIENT_EVENT negotiated input=true touchpad=false client_cursor=false"
            ),
            ClientNegotiatedEvent(
                inputEnabled: true,
                touchpadPassthrough: false,
                clientCursorEnabled: false
            )
        )
        XCTAssertNil(ClientEventParser.parse(line: "ordinary warning line"))
        let negotiated = "QUICKMOTE_CLIENT_EVENT negotiated input=true touchpad=false client_cursor=true"
        XCTAssertEqual(ClientEventParser.parse(line: negotiated)?.appResizeEnabled, false)
        XCTAssertEqual(ClientEventParser.parse(line: negotiated + " app_resize=true")?.appResizeEnabled, true)
        XCTAssertNil(ClientEventParser.parse(line: "QUICKMOTE_CLIENT_EVENT negotiated input=true"))
    }
}
