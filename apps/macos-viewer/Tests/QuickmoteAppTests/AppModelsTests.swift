import XCTest
@testable import QuickmoteAppCore

final class AppModelsTests: XCTestCase {
    private static let sampleTailscaleAddr = "\(100).\(64).10.20:4433"
    private static let sampleFingerprint = String(repeating: "ab", count: 32)
    private static let sampleColonFingerprint = Array(repeating: "ab", count: 32).joined(separator: ":")

    func testDecodeDevicesListResponseMatchesQuickmoteCliJson() throws {
        let json = """
        {
          "schema_version": 1,
          "command": "devices",
          "action": "list",
          "count": 2,
          "devices": [
            {
              "device_id": "qm-dev-001",
              "name": "Ubuntu Workstation",
              "address": "\(Self.sampleTailscaleAddr)",
              "paired": true,
              "favorite": true,
              "online": true,
              "connection_type": "direct",
              "permissions": "view,control,clipboard",
              "can_connect": true,
              "can_wake": false
            },
            {
              "device_id": "qm-dev-002",
              "name": "Studio Mac",
              "address": null,
              "paired": false,
              "favorite": false,
              "online": false,
              "connection_type": "relayed",
              "permissions": null,
              "can_connect": false,
              "can_wake": false
            }
          ]
        }
        """

        let decoded = try JSONDecoder().decode(DevicesListResponse.self, from: Data(json.utf8))
        XCTAssertEqual(decoded.schemaVersion, 1)
        XCTAssertEqual(decoded.command, "devices")
        XCTAssertEqual(decoded.action, "list")
        XCTAssertEqual(decoded.count, 2)
        XCTAssertEqual(decoded.devices.count, 2)

        let first = decoded.devices[0]
        XCTAssertEqual(first.id, "qm-dev-001")
        XCTAssertEqual(first.name, "Ubuntu Workstation")
        XCTAssertEqual(first.address, Self.sampleTailscaleAddr)
        XCTAssertTrue(first.paired)
        XCTAssertTrue(first.favorite)
        XCTAssertTrue(first.online)
        XCTAssertEqual(first.connectionType, "direct")
        XCTAssertEqual(first.parsedPermissions, .mvpDefault)
        XCTAssertTrue(first.canConnect)
        XCTAssertFalse(first.canWake)

        let second = decoded.devices[1]
        XCTAssertNil(second.address)
        XCTAssertEqual(second.parsedPermissions, .empty)
        XCTAssertFalse(second.canConnect)
    }

    func testDecodeStatusResponseHandlesInitializedAndNullIdentity() throws {
        let initializedJson = """
        {
          "schema_version": 1,
          "command": "status",
          "device_id": "qm-host-42",
          "fingerprint": "\(Self.sampleColonFingerprint)",
          "storage_mode": "persistent",
          "paired_devices_active": 3,
          "active_sessions": 1,
          "tailscale": {
            "available": true,
            "status": "available",
            "peer_count": 4,
            "online_peers": 2,
            "direct_peers": 1,
            "relayed_peers": 1
          }
        }
        """

        let status = try JSONDecoder().decode(StatusResponse.self, from: Data(initializedJson.utf8))
        XCTAssertEqual(status.deviceId, "qm-host-42")
        XCTAssertEqual(status.fingerprint, Self.sampleColonFingerprint)
        XCTAssertEqual(status.storageMode, "persistent")
        XCTAssertEqual(status.pairedDevicesActive, 3)
        XCTAssertEqual(status.activeSessions, 1)
        XCTAssertTrue(status.tailscale.available)
        XCTAssertEqual(status.tailscale.peerCount, 4)
        XCTAssertEqual(status.tailscale.onlinePeers, 2)
        XCTAssertEqual(status.tailscale.directPeers, 1)
        XCTAssertEqual(status.tailscale.relayedPeers, 1)

        let uninitializedJson = """
        {
          "schema_version": 1,
          "command": "status",
          "device_id": null,
          "fingerprint": null,
          "storage_mode": "persistent",
          "paired_devices_active": 0,
          "active_sessions": 0,
          "tailscale": {
            "available": false,
            "status": "unavailable",
            "peer_count": 0,
            "online_peers": 0,
            "direct_peers": 0,
            "relayed_peers": 0
          }
        }
        """
        let emptyStatus = try JSONDecoder().decode(StatusResponse.self, from: Data(uninitializedJson.utf8))
        XCTAssertNil(emptyStatus.deviceId)
        XCTAssertNil(emptyStatus.fingerprint)
        XCTAssertFalse(emptyStatus.tailscale.available)
    }

    func testDecodePairGenerateAndAcceptResponses() throws {
        let qrUri = "quickmote://pair?host=qm-host-1&fp=\(Self.sampleFingerprint)&code=ABCD-EFGH&addr=\(Self.sampleTailscaleAddr)&name=MacBook%20Pro"
        let genJson = """
        {
          "schema_version": 1,
          "command": "pair",
          "action": "generate",
          "portable": false,
          "host_device_id": "qm-host-1",
          "host_name": "MacBook Pro",
          "host_fingerprint": "\(Self.sampleColonFingerprint)",
          "code": "ABCD-EFGH",
          "qr_uri": "\(qrUri)",
          "ttl_secs": 300,
          "expires_at_secs": 1700000300
        }
        """
        let generated = try JSONDecoder().decode(PairGenerateResponse.self, from: Data(genJson.utf8))
        XCTAssertEqual(generated.hostDeviceId, "qm-host-1")
        XCTAssertEqual(generated.hostName, "MacBook Pro")
        XCTAssertEqual(generated.code, "ABCD-EFGH")
        XCTAssertEqual(generated.qrUri, qrUri)
        XCTAssertEqual(generated.ttlSecs, 300)
        XCTAssertEqual(generated.expiresAtSecs, 1_700_000_300)

        let acceptJson = """
        {
          "schema_version": 1,
          "command": "pair",
          "action": "accept",
          "paired": true,
          "confirmation_code": "123-456",
          "peer_device_id": "qm-peer-9",
          "peer_name": "Ubuntu Desktop",
          "peer_fingerprint": "\(Self.sampleColonFingerprint)",
          "permissions": "view,control,clipboard"
        }
        """
        let accepted = try JSONDecoder().decode(PairAcceptResponse.self, from: Data(acceptJson.utf8))
        XCTAssertTrue(accepted.paired)
        XCTAssertEqual(accepted.confirmationCode, "123-456")
        XCTAssertEqual(accepted.peerDeviceId, "qm-peer-9")
        XCTAssertEqual(accepted.peerName, "Ubuntu Desktop")
        XCTAssertEqual(accepted.permissions, "view,control,clipboard")

        let remoteJson = """
        {
          "schema_version": 1,
          "command": "pair",
          "action": "remote",
          "paired": true,
          "host_device_id": "qm-host-99",
          "host_name": "Linux Studio",
          "host_fingerprint": "\(Self.sampleColonFingerprint)",
          "address": "\(Self.sampleTailscaleAddr)",
          "permissions": "view,control,clipboard"
        }
        """
        let remote = try JSONDecoder().decode(PairRemoteResponse.self, from: Data(remoteJson.utf8))
        XCTAssertTrue(remote.paired)
        XCTAssertEqual(remote.action, "remote")
        XCTAssertEqual(remote.hostDeviceId, "qm-host-99")
        XCTAssertEqual(remote.hostName, "Linux Studio")
        XCTAssertEqual(remote.hostFingerprint, Self.sampleColonFingerprint)
        XCTAssertEqual(remote.address, Self.sampleTailscaleAddr)
        XCTAssertEqual(remote.permissions, "view,control,clipboard")
    }

    func testHostEventPairedEquality() {
        let event = HostEvent.paired(peer: "MacBook Pro")
        XCTAssertEqual(event, .paired(peer: "MacBook Pro"))
        XCTAssertNotEqual(event, .paired(peer: "Linux Laptop"))
        XCTAssertNotEqual(event, .connected)
    }

    func testDecodeDiagnosticsSupportsBothRustAndShortEncoderKeys() throws {
        let rustJson = """
        {
          "schema_version": 1,
          "command": "diagnostics",
          "platform": "macos-aarch64",
          "encoder_capabilities": ["videotoolbox-hevc", "videotoolbox-h264"],
          "decoder_capabilities": ["videotoolbox", "software"],
          "tailscale": {
            "available": true,
            "status": "available",
            "peer_count": 2,
            "online_peers": 1,
            "direct_peers": 1,
            "relayed_peers": 0
          },
          "process_rss_mb": 24.5,
          "binary_size_mb": 8.2,
          "paired_devices_active": 1
        }
        """
        let diag1 = try JSONDecoder().decode(DiagnosticsResponse.self, from: Data(rustJson.utf8))
        XCTAssertEqual(diag1.platform, "macos-aarch64")
        XCTAssertEqual(diag1.encoders, ["videotoolbox-hevc", "videotoolbox-h264"])
        XCTAssertEqual(diag1.decoders, ["videotoolbox", "software"])
        XCTAssertEqual(diag1.processRssMb, 24.5)
        XCTAssertEqual(diag1.binarySizeMb, 8.2)
        XCTAssertEqual(diag1.pairedDevicesActive, 1)

        let shortJson = """
        {
          "platform": "macos-aarch64",
          "encoders": ["videotoolbox"],
          "decoders": ["videotoolbox"],
          "tailscale": {
            "available": false,
            "status": "unavailable",
            "peer_count": 0,
            "online_peers": 0,
            "direct_peers": 0,
            "relayed_peers": 0
          },
          "process_rss_mb": null,
          "binary_size_mb": 7.5,
          "paired_devices_active": 0
        }
        """
        let diag2 = try JSONDecoder().decode(DiagnosticsResponse.self, from: Data(shortJson.utf8))
        XCTAssertEqual(diag2.encoders, ["videotoolbox"])
        XCTAssertEqual(diag2.decoders, ["videotoolbox"])
        XCTAssertNil(diag2.processRssMb)
    }

    func testPermissionSetParsesAndFormatsCsv() {
        XCTAssertEqual(PermissionSet.parseCSV("view,control,clipboard"), .mvpDefault)
        XCTAssertEqual(PermissionSet.parseCSV("VIEW, Clipboard "), PermissionSet(view: true, control: false, clipboard: true))
        XCTAssertEqual(PermissionSet.parseCSV("view"), .viewOnly)
        XCTAssertEqual(PermissionSet.parseCSV("none"), .empty)
        XCTAssertEqual(PermissionSet.parseCSV(nil), .empty)
        XCTAssertEqual(PermissionSet.parseCSV("default"), .mvpDefault)

        XCTAssertEqual(PermissionSet.mvpDefault.csvString, "view,control,clipboard")
        XCTAssertEqual(PermissionSet.viewOnly.csvString, "view")
        XCTAssertEqual(PermissionSet.empty.csvString, "none")
        XCTAssertEqual(PermissionSet(view: true, control: false, clipboard: true).csvString, "view,clipboard")
    }

    func testQrPairingUriParsesValidAndRejectsInvalidUris() throws {
        let encodedAddr = Self.sampleTailscaleAddr.replacingOccurrences(of: ":", with: "%3A")
        let uri = "quickmote://pair?host=qm-host-1&fp=\(Self.sampleFingerprint)&code=WXYZ-2345&addr=\(encodedAddr)&name=Work%20MacBook"

        let parsed = try QrPairingUri.parse(uri)
        XCTAssertEqual(parsed.hostDeviceId, "qm-host-1")
        XCTAssertEqual(parsed.fingerprint, Self.sampleFingerprint)
        XCTAssertEqual(parsed.code, "WXYZ-2345")
        XCTAssertEqual(parsed.address, Self.sampleTailscaleAddr)
        XCTAssertEqual(parsed.hostName, "Work MacBook")

        let uriNoName = "quickmote://pair?host=qm-host-2&fp=\(Self.sampleFingerprint)&code=ABCD-EFGH&addr=127.0.0.1:4433"
        let parsedNoName = try QrPairingUri.parse(uriNoName)
        XCTAssertNil(parsedNoName.hostName)
        XCTAssertEqual(parsedNoName.address, "127.0.0.1:4433")

        XCTAssertThrowsError(try QrPairingUri.parse("https://example.com"))
        XCTAssertThrowsError(try QrPairingUri.parse("quickmote://pair?host=only"))
        XCTAssertThrowsError(try QrPairingUri.parse("quickmote://pair?host=&fp=abc&code=1234&addr=127.0.0.1:4433"))
    }

    func testAppSettingsDefaultsAndCliOptionsParsing() throws {
        let defaults = AppSettings()
        XCTAssertEqual(defaults.language, .en)
        XCTAssertEqual(defaults.hostPort, 4433)
        XCTAssertEqual(defaults.cursorMode, .local)
        XCTAssertEqual(defaults.inputMode, .autoTranslate)
        XCTAssertTrue(defaults.captureGestures)
        XCTAssertFalse(defaults.portableMode)
        XCTAssertFalse(defaults.rememberPairing)
        XCTAssertFalse(defaults.allowLoopback)
        XCTAssertEqual(defaults.qualityProfile, .auto)
        XCTAssertEqual(defaults.resolutionScale, .auto)
        XCTAssertNil(defaults.maxBitrateKbps)

        let parsedSelfTest = try AppCliOptions.parse(["--self-test"])
        XCTAssertTrue(parsedSelfTest.selfTest)
        XCTAssertFalse(parsedSelfTest.showHelp)
        XCTAssertNil(parsedSelfTest.language)

        let parsedLang = try AppCliOptions.parse(["--lang", "pl"])
        XCTAssertEqual(parsedLang.language, .pl)
        XCTAssertFalse(parsedLang.selfTest)

        let parsedHelp = try AppCliOptions.parse(["--help"])
        XCTAssertTrue(parsedHelp.showHelp)

        XCTAssertThrowsError(try AppCliOptions.parse(["--lang", "de"]))
        XCTAssertThrowsError(try AppCliOptions.parse(["--unknown-flag"]))
    }

    func testAppSettingsBackwardCompatibleDecodingAndRoundTripPersistence() throws {
        // Legacy JSON saved before qualityProfile/resolutionScale/maxBitrateKbps existed.
        let legacyJson = """
        {
          "language": "pl",
          "hostPort": 5443,
          "cursorMode": "embedded",
          "inputMode": "physical",
          "portableMode": true,
          "rememberPairing": true,
          "allowLoopback": true,
          "hostFps": 30,
          "reconnectWindowSecs": 90
        }
        """
        let decodedLegacy = try JSONDecoder().decode(AppSettings.self, from: Data(legacyJson.utf8))
        XCTAssertEqual(decodedLegacy.language, .pl)
        XCTAssertEqual(decodedLegacy.hostPort, 5443)
        XCTAssertEqual(decodedLegacy.cursorMode, .embedded)
        XCTAssertEqual(decodedLegacy.inputMode, .physical)
        XCTAssertTrue(decodedLegacy.captureGestures)
        XCTAssertTrue(decodedLegacy.portableMode)
        XCTAssertTrue(decodedLegacy.rememberPairing)
        XCTAssertTrue(decodedLegacy.allowLoopback)
        XCTAssertEqual(decodedLegacy.hostFps, 30)
        XCTAssertEqual(decodedLegacy.reconnectWindowSecs, 90)
        XCTAssertEqual(decodedLegacy.qualityProfile, .auto)
        XCTAssertEqual(decodedLegacy.resolutionScale, .auto)
        XCTAssertNil(decodedLegacy.maxBitrateKbps)

        // Full settings with new quality/resolution/bitrate fields round-trip via UserDefaults.
        let suiteName = "io.quickmote.tests.settings.\(UUID().uuidString)"
        let userDefaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { userDefaults.removePersistentDomain(forName: suiteName) }

        var custom = AppSettings(
            language: .pl,
            hostPort: 4555,
            cursorMode: .local,
            inputMode: .autoTranslate,
            portableMode: false,
            rememberPairing: false,
            allowLoopback: true,
            hostFps: 60,
            reconnectWindowSecs: 120,
            qualityProfile: .coding,
            resolutionScale: .scale75,
            maxBitrateKbps: 28_000
        )
        custom.captureGestures = false
        custom.save(to: userDefaults)
        let loaded = AppSettings.load(from: userDefaults)
        XCTAssertEqual(loaded, custom)
    }

    func testMacPermissionsSnapshotTracksGestureBlockingReadiness() {
        let none = MacPermissionsSnapshot(
            accessibilityGranted: false,
            inputMonitoringGranted: false,
            screenRecordingGranted: false
        )
        XCTAssertFalse(none.gestureBlockingReady)
        XCTAssertTrue(none.needsGesturePermissionBanner)

        let accessibilityOnly = MacPermissionsSnapshot(
            accessibilityGranted: true,
            inputMonitoringGranted: false,
            screenRecordingGranted: false
        )
        XCTAssertTrue(accessibilityOnly.gestureBlockingReady)
        XCTAssertFalse(accessibilityOnly.needsGesturePermissionBanner)

        let allGranted = MacPermissionsSnapshot(
            accessibilityGranted: true,
            inputMonitoringGranted: true,
            screenRecordingGranted: true
        )
        XCTAssertTrue(allGranted.gestureBlockingReady)
        XCTAssertFalse(allGranted.needsGesturePermissionBanner)

        XCTAssertTrue(MacPermissionSettingsURL.accessibility.hasPrefix("x-apple.systempreferences:"))
        XCTAssertTrue(MacPermissionSettingsURL.inputMonitoring.hasPrefix("x-apple.systempreferences:"))
        XCTAssertTrue(MacPermissionSettingsURL.screenRecording.hasPrefix("x-apple.systempreferences:"))
    }

    func testAppLaunchModeDetectsViewerInvocationsCleanly() {
        XCTAssertFalse(AppLaunchMode.isViewerInvocation([]))
        XCTAssertFalse(AppLaunchMode.isViewerInvocation(["--lang", "pl"]))
        XCTAssertFalse(AppLaunchMode.isViewerInvocation(["--self-test"]))
        XCTAssertFalse(AppLaunchMode.isViewerInvocation(["-psn_0_12345"]))

        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--viewer"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--lang", "pl", "--title", "marcin-linux", "--enable-input"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--lang", "en", "--title=Work Linux"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--touchpad-passthrough"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--show-local-cursor"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--hud", "off"]))
        XCTAssertTrue(AppLaunchMode.isViewerInvocation(["--input-mode=physical"]))

        XCTAssertEqual(
            AppLaunchMode.viewerArguments(from: ["--viewer", "--lang", "pl", "--enable-input"]),
            ["--lang", "pl", "--enable-input"]
        )
        XCTAssertEqual(
            AppLaunchMode.viewerArguments(from: ["--lang", "pl", "--title", "Linux"]),
            ["--lang", "pl", "--title", "Linux"]
        )
    }

    func testTailscaleOutputParserExtractsValidIPv4AndRejectsGuiErrorText() {
        XCTAssertEqual(TailscaleOutputParser.firstIPv4(in: "100.64.0.1\n"), "100.64.0.1")
        XCTAssertEqual(
            TailscaleOutputParser.firstIPv4(in: "Warning: client version mismatch\n  100.127.255.254  \n"),
            "100.127.255.254"
        )
        XCTAssertNil(
            TailscaleOutputParser.firstIPv4(
                in: "The Tailscale GUI failed to start: Cannot run Tailscale GUI. Another instance is already running.\n"
            )
        )
        XCTAssertNil(TailscaleOutputParser.firstIPv4(in: "fd7a:115c:a1e0::1\n"))
        XCTAssertNil(TailscaleOutputParser.firstIPv4(in: "100.64.0.999\n"))
        XCTAssertNil(TailscaleOutputParser.firstIPv4(in: "100.064.0.1\n"))
        XCTAssertNil(TailscaleOutputParser.firstIPv4(in: ""))
    }
}
