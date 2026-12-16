import Foundation

/// Errors produced when parsing `QuickmoteViewer` command-line flags.
public enum CliParseError: Error, Equatable, CustomStringConvertible, Sendable {
    case unknownOption(String)
    case missingValue(String)
    case invalidLanguage(String)
    case invalidHudMode(String)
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
    public var selfTest: Bool
    public var showHelp: Bool
    public var showVersion: Bool

    public init(
        language: ViewerLanguage = .en,
        windowTitle: String? = nil,
        hudVisible: Bool = true,
        selfTest: Bool = false,
        showHelp: Bool = false,
        showVersion: Bool = false
    ) {
        self.language = language
        self.windowTitle = windowTitle
        self.hudVisible = hudVisible
        self.selfTest = selfTest
        self.showHelp = showHelp
        self.showVersion = showVersion
    }

    public static let usageText: String = """
    QuickmoteViewer \(appVersion) — Native macOS desktop viewer for Quickmote

    USAGE:
      QuickmoteViewer [OPTIONS]

    OPTIONS:
      --lang <en|pl>      UI language (default: en)
      --title <string>    Custom window title
      --hud <on|off>      Initial diagnostics HUD visibility (default: on)
      --self-test         Run headless binary protocol, CGImage, localization, and latency self-test
      -h, --help          Show this help message and exit
      -V, --version       Show version information and exit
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
