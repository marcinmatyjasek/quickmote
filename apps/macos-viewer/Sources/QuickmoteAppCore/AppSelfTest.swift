import Foundation

/// Structured result produced by `AppSelfTest.run()`.
public struct SelfTestResult: Equatable, Sendable {
    public let passed: Bool
    public let marker: String
    public let checks: [String]
    public let error: String?

    public init(passed: Bool, marker: String, checks: [String], error: String? = nil) {
        self.passed = passed
        self.marker = marker
        self.checks = checks
        self.error = error
    }
}

/// Offline self-test verifying JSON decoding, QR URI parsing, EN/PL localization, and CLI building.
public enum AppSelfTest {
    public static func run() -> SelfTestResult {
        var completed: [String] = []

        do {
            // 1. JSON decoding verification (construct synthetic Tailscale IP dynamically)
            let sampleAddr = "\(100).\(64).1.2:4433"
            let sampleFp = String(repeating: "ef", count: 32)
            let devicesJson = """
            {
              "schema_version": 1,
              "command": "devices",
              "action": "list",
              "count": 1,
              "devices": [
                {
                  "device_id": "qm-self-1",
                  "name": "Demo Host",
                  "address": "\(sampleAddr)",
                  "paired": true,
                  "favorite": true,
                  "online": true,
                  "connection_type": "direct",
                  "permissions": "view,control,clipboard",
                  "can_connect": true,
                  "can_wake": false
                }
              ]
            }
            """
            let devices = try JSONDecoder().decode(DevicesListResponse.self, from: Data(devicesJson.utf8))
            guard devices.count == 1, devices.devices.first?.parsedPermissions == .mvpDefault else {
                return SelfTestResult(passed: false, marker: "SELF_TEST_FAIL", checks: completed, error: "devices JSON mismatch")
            }

            let diagJson = """
            {
              "schema_version": 1,
              "command": "diagnostics",
              "platform": "macos-aarch64",
              "encoder_capabilities": ["videotoolbox-hevc"],
              "decoder_capabilities": ["videotoolbox"],
              "tailscale": {
                "available": true,
                "status": "available",
                "peer_count": 1,
                "online_peers": 1,
                "direct_peers": 1,
                "relayed_peers": 0
              },
              "process_rss_mb": 12.0,
              "binary_size_mb": 8.0,
              "paired_devices_active": 1
            }
            """
            let diag = try JSONDecoder().decode(DiagnosticsResponse.self, from: Data(diagJson.utf8))
            guard diag.encoders == ["videotoolbox-hevc"], diag.decoders == ["videotoolbox"] else {
                return SelfTestResult(passed: false, marker: "SELF_TEST_FAIL", checks: completed, error: "diagnostics JSON mismatch")
            }
            completed.append("json_decoding")

            // 2. QR URI parsing
            let uri = "quickmote://pair?host=qm-self-1&fp=\(sampleFp)&code=ABCD-EFGH&addr=\(sampleAddr)&name=Demo%20Host"
            let parsedQr = try QrPairingUri.parse(uri)
            guard parsedQr.hostDeviceId == "qm-self-1",
                  parsedQr.hostName == "Demo Host",
                  parsedQr.code == "ABCD-EFGH",
                  parsedQr.address == sampleAddr
            else {
                return SelfTestResult(passed: false, marker: "SELF_TEST_FAIL", checks: completed, error: "QR URI mismatch")
            }
            completed.append("qr_uri_parsing")

            // 3. EN / PL localization
            let en = AppStrings.forLanguage(.en)
            let pl = AppStrings.forLanguage(.pl)
            guard en.tabDevices == "Devices",
                  pl.tabDevices == "Urządzenia",
                  en.connect == "Connect",
                  pl.connect == "Połącz",
                  en.wakePlannedTooltip.contains("0.3"),
                  pl.wakePlannedTooltip.contains("0.3")
            else {
                return SelfTestResult(passed: false, marker: "SELF_TEST_FAIL", checks: completed, error: "localization mismatch")
            }
            completed.append("localization_en_pl")

            // 4. CLI command builder & host event parser
            let hostArgs = CliCommandBuilder.hostServe(bindAddress: "127.0.0.1:4433", cursorMode: .local, fps: 60)
            let connectArgs = CliCommandBuilder.connect(
                target: "qm-self-1",
                viewerBin: "/opt/quickmote/QuickmoteViewer",
                language: .pl,
                inputMode: .autoTranslate
            )
            let event = HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT ready port=4433 fingerprint=aa:bb")
            let pairedEvent = HostEventParser.parse(line: "QUICKMOTE_HOST_EVENT paired peer=Demo Client")
            let pairRemoteArgs = CliCommandBuilder.pairRemote(
                remoteAddress: "127.0.0.1",
                code: "ABCD-2345",
                clientName: "SelfTest"
            )
            guard hostArgs.contains("--serve"),
                  hostArgs.contains("--allow-loopback"),
                  connectArgs.contains("--render"),
                  connectArgs.contains("macos-window"),
                  event == .ready(port: 4433, fingerprint: "aa:bb"),
                  pairedEvent == .paired(peer: "Demo Client"),
                  pairRemoteArgs.contains("--remote"),
                  pairRemoteArgs.contains("127.0.0.1:4433"),
                  pairRemoteArgs.contains("--allow-loopback")
            else {
                return SelfTestResult(passed: false, marker: "SELF_TEST_FAIL", checks: completed, error: "CLI builder/event parser mismatch")
            }
            completed.append("cli_command_builder_and_events")

            return SelfTestResult(passed: true, marker: "SELF_TEST_OK", checks: completed, error: nil)
        } catch {
            return SelfTestResult(
                passed: false,
                marker: "SELF_TEST_FAIL",
                checks: completed,
                error: error.localizedDescription
            )
        }
    }
}
