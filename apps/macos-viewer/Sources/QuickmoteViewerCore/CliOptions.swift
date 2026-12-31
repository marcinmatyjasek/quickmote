import Foundation

/// Errors produced when parsing `QuickmoteViewer` command-line flags.
public enum CliParseError: Error, Equatable, CustomStringConvertible, Sendable {
    case unknownOption(String)
    case missingValue(String)
    case invalidLanguage(String)
    case invalidHudMode(String)
    case invalidInputMode(String)
    case unexpectedArgument(String)

    public var description: String {
        switch self {
        case .unknownOption(let flag):
            return "Unknown option: \(flag)"
        case .missingValue(let flag):
            return "Missing required value for option: \(flag)"
        case .invalidLanguage(let value):
            return "Invalid language '\(value)'. Expected 'en' or 'pl'."
        case .invalidHudMode(let value):
            return "Invalid HUD mode '\(value)'. Expected 'on' or 'off'."
        case .invalidInputMode(let value):
            return "Invalid input mode '\(value)'. Expected 'auto-translate' or 'physical'."
        case .unexpectedArgument(let arg):
            return "Unexpected positional argument: \(arg)"
        }
    }
}

/// Parsed command-line configuration for `QuickmoteViewer`.
public struct ViewerCliOptions: Equatable, Sendable {
    public static let appVersion = "0.2.0"

    public var language: ViewerLanguage
    public var windowTitle: String?
    public var hudVisible: Bool
    public var enableInput: Bool
    public var inputModeLabel: String
    public var touchpadPassthrough: Bool
    public var showLocalCursor: Bool
    public var isAppWindow: Bool
    public var appResizeEnabled = false
    public var deviceBadge: String?
    public var enableCornerDwell: Bool
    public var gameModeEnabled: Bool
    public var selfTest: Bool
    public var showHelp: Bool
    public var showVersion: Bool

    public init(
        language: ViewerLanguage = .en,
        windowTitle: String? = nil,
        hudVisible: Bool = true,
        enableInput: Bool = false,
        inputModeLabel: String = "auto-translate",
        touchpadPassthrough: Bool = false,
        showLocalCursor: Bool = false,
        isAppWindow: Bool = false,
        deviceBadge: String? = nil,
        enableCornerDwell: Bool = false,
        gameModeEnabled: Bool = false,
        selfTest: Bool = false,
        showHelp: Bool = false,
        showVersion: Bool = false
    ) {
        self.language = language
        self.windowTitle = windowTitle
        self.hudVisible = hudVisible
        self.enableInput = enableInput
        self.inputModeLabel = inputModeLabel
        self.touchpadPassthrough = touchpadPassthrough
        self.showLocalCursor = showLocalCursor
        self.isAppWindow = isAppWindow
        self.deviceBadge = deviceBadge
        self.enableCornerDwell = enableCornerDwell
        self.gameModeEnabled = gameModeEnabled
        self.selfTest = selfTest
        self.showHelp = showHelp
        self.showVersion = showVersion
    }

    public static let usageText: String = """
    QuickmoteViewer \(appVersion) — Native macOS desktop viewer for Quickmote

    USAGE:
      QuickmoteViewer [OPTIONS]

    OPTIONS:
      --lang <en|pl>                        UI language (default: en)
      --title <string>                      Custom window title
      --hud <on|off>                        Initial diagnostics HUD visibility (default: on)
      --enable-input                        Enable mouse and keyboard capture over stdout (QM3P/QM3I/QM3T)
      --input-mode <auto-translate|physical>
                                            Input mapping mode label (default: auto-translate)
      --touchpad-passthrough                Enable native multitouch trackpad passthrough over stdout (QM3T)
      --show-local-cursor                   Keep native macOS local cursor visible (0ms mode when host hides cursor)
      --app-window                          Treat this window as a Seamless Apps remote window (disables auto-centering)
      --resize-app                          Forward app viewport changes to a compatible host
      --device-badge <string>               Compact host device badge shown in the titlebar
      --corner-dwell                        Enable optional 1-second corner dwell controls (auto-disabled in Game Mode)
      --game-mode                           Enable Game Mode relative pointer capture with visible escape hint
      --self-test                           Run headless binary protocol, CGImage, localization, and latency self-test
      -h, --help                            Show this help message and exit
      -V, --version                         Show version information and exit
    """

    /// Parses command-line arguments (excluding `argv[0]`).
    public static func parse(_ arguments: [String]) throws -> ViewerCliOptions {
        var options = ViewerCliOptions()
        var index = 0

        while index < arguments.count {
            let arg = arguments[index]

            let flag: String
            let inlineValue: String?
            if arg.hasPrefix("--"), let eqIdx = arg.firstIndex(of: "=") {
                flag = String(arg[..<eqIdx])
                inlineValue = String(arg[arg.index(after: eqIdx)...])
            } else {
                flag = arg
                inlineValue = nil
            }

            func nextValue() throws -> String {
                if let inlineValue {
                    return inlineValue
                }
                let nextIndex = index + 1
                guard nextIndex < arguments.count else {
                    throw CliParseError.missingValue(flag)
                }
                index = nextIndex
                return arguments[nextIndex]
            }

            switch flag {
            case "--lang":
                let raw = try nextValue()
                guard let parsed = ViewerLanguage.parse(raw) else {
                    throw CliParseError.invalidLanguage(raw)
                }
                options.language = parsed

            case "--title":
                options.windowTitle = try nextValue()

            case "--hud":
                let raw = try nextValue().trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                switch raw {
                case "on":
                    options.hudVisible = true
                case "off":
                    options.hudVisible = false
                default:
                    throw CliParseError.invalidHudMode(raw)
                }

            case "--enable-input":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.enableInput = true

            case "--input-mode":
                let raw = try nextValue().trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                switch raw {
                case "auto-translate", "physical":
                    options.inputModeLabel = raw
                default:
                    throw CliParseError.invalidInputMode(raw)
                }

            case "--touchpad-passthrough":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.touchpadPassthrough = true

            case "--show-local-cursor":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.showLocalCursor = true

            case "--app-window":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.isAppWindow = true

            case "--resize-app":
                guard inlineValue == nil else { throw CliParseError.unknownOption(arg) }
                options.appResizeEnabled = true

            case "--device-badge":
                options.deviceBadge = try nextValue()

            case "--corner-dwell":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.enableCornerDwell = true

            case "--game-mode":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.gameModeEnabled = true

            case "--self-test":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.selfTest = true

            case "--help", "-h":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.showHelp = true

            case "--version", "-V":
                if inlineValue != nil {
                    throw CliParseError.unknownOption(arg)
                }
                options.showVersion = true

            default:
                if arg.hasPrefix("-") {
                    throw CliParseError.unknownOption(arg)
                } else {
                    throw CliParseError.unexpectedArgument(arg)
                }
            }

            index += 1
        }

        return options
    }
}
