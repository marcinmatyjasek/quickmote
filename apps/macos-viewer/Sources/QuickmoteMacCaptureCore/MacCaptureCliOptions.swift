import Foundation

/// Pixel layout supported by the macOS ScreenCaptureKit host capture bridge.
public enum MacCapturePixelFormat: String, Equatable, Sendable {
    case bgra8 = "bgra8"
    case nv12 = "nv12"

    /// Wire byte written at offset 20 of the 41-byte `QMMC` header.
    public var wireByte: UInt8 {
        switch self {
        case .bgra8:
            return 0
        case .nv12:
            return 1
        }
    }

    /// Parses a `QMMC` header pixel-format byte.
    public init?(wireByte: UInt8) {
        switch wireByte {
        case 0:
            self = .bgra8
        case 1:
            self = .nv12
        default:
            return nil
        }
    }

    /// Parses a CLI pixel-format argument (`bgra8` or `nv12`).
    public init?(cliValue: String) {
        self.init(rawValue: cliValue.lowercased())
    }

    /// Returns the exact tightly packed byte length of a single frame, or `nil`
    /// when dimensions are zero, incompatible with NV12 chroma subsampling, or overflow `Int`.
    public func bytesPerFrame(width: UInt32, height: UInt32) -> Int? {
        guard width > 0, height > 0 else {
            return nil
        }
        let w = Int(width)
        let h = Int(height)
        switch self {
        case .bgra8:
            let (pixels, pOverflow) = w.multipliedReportingOverflow(by: h)
            guard !pOverflow else { return nil }
            let (bytes, bOverflow) = pixels.multipliedReportingOverflow(by: 4)
            return bOverflow ? nil : bytes
        case .nv12:
            guard width % 2 == 0, height % 2 == 0 else {
                return nil
            }
            let (yPlane, yOverflow) = w.multipliedReportingOverflow(by: h)
            guard !yOverflow else { return nil }
            let (uvPlane, uvOverflow) = w.multipliedReportingOverflow(by: h / 2)
            guard !uvOverflow else { return nil }
            let (total, sumOverflow) = yPlane.addingReportingOverflow(uvPlane)
            return sumOverflow ? nil : total
        }
    }
}

/// Video codec preference for `--encode` direct VideoToolbox streaming mode.
public enum MacCaptureVideoCodec: String, Equatable, Sendable {
    case auto = "auto"
    case hevc = "hevc"
    case h264 = "h264"

    /// Parses a CLI codec argument (`auto`, `hevc`, `h265`, `h264`, or `avc`).
    public init?(cliValue: String) {
        switch cliValue.lowercased() {
        case "auto":
            self = .auto
        case "hevc", "h265":
            self = .hevc
        case "h264", "avc":
            self = .h264
        default:
            return nil
        }
    }
}

/// Errors produced when parsing `QuickmoteMacCapture` CLI arguments.
public enum MacCaptureCliParseError: Error, Equatable, CustomStringConvertible {
    case unknownOption(String)
    case missingValue(String)
    case invalidValue(option: String, value: String)
    case unexpectedArgument(String)

    public var description: String {
        switch self {
        case .unknownOption(let flag):
            return "unknown option: \(flag)"
        case .missingValue(let flag):
            return "missing value for option: \(flag)"
        case .invalidValue(let option, let value):
            return "invalid value '\(value)' for option \(option)"
        case .unexpectedArgument(let arg):
            return "unexpected positional argument: \(arg)"
        }
    }
}

/// Parsed command-line options for the `QuickmoteMacCapture` executable.
public struct MacCaptureCliOptions: Equatable, Sendable {
    public var width: UInt32
    public var height: UInt32
    public var scalePercent: UInt32
    public var fps: UInt32
    public var pixelFormat: MacCapturePixelFormat
    public var displayId: UInt32?
    public var windowId: UInt32?
    public var findWindow: String?
    public var excludeWindowIds: Set<UInt32>
    public var checkApp: String?
    public var terminateAppPid: Int32?
    public var frames: UInt64
    public var hideCursor: Bool
    public var fitHeightUltrawide: Bool
    public var captureAudio: Bool
    public var encode: Bool
    public var codec: MacCaptureVideoCodec
    public var bitrateKbps: UInt32
    public var gopSize: UInt32
    public var probeJson: Bool
    public var probeFrames: UInt32
    public var selfTest: Bool
    public var showHelp: Bool

    public init(
        width: UInt32 = 0,
        height: UInt32 = 0,
        scalePercent: UInt32 = 100,
        fps: UInt32 = 60,
        pixelFormat: MacCapturePixelFormat = .nv12,
        displayId: UInt32? = nil,
        windowId: UInt32? = nil,
        findWindow: String? = nil,
        excludeWindowIds: Set<UInt32> = [],
        checkApp: String? = nil,
        terminateAppPid: Int32? = nil,
        frames: UInt64 = 0,
        hideCursor: Bool = false,
        fitHeightUltrawide: Bool = false,
        captureAudio: Bool = false,
        encode: Bool = false,
        codec: MacCaptureVideoCodec = .hevc,
        bitrateKbps: UInt32 = 15_000,
        gopSize: UInt32 = 120,
        probeJson: Bool = false,
        probeFrames: UInt32 = 3,
        selfTest: Bool = false,
        showHelp: Bool = false
    ) {
        self.width = width
        self.height = height
        self.scalePercent = scalePercent
        self.fps = fps
        self.pixelFormat = pixelFormat
        self.displayId = displayId
        self.windowId = windowId
        self.findWindow = findWindow
        self.excludeWindowIds = excludeWindowIds
        self.checkApp = checkApp
        self.terminateAppPid = terminateAppPid
        self.frames = frames
        self.hideCursor = hideCursor
        self.fitHeightUltrawide = fitHeightUltrawide
        self.captureAudio = captureAudio
        self.encode = encode
        self.codec = codec
        self.bitrateKbps = bitrateKbps
        self.gopSize = gopSize
        self.probeJson = probeJson
        self.probeFrames = probeFrames
        self.selfTest = selfTest
        self.showHelp = showHelp
    }

    public static let usageText: String = """
    Usage: QuickmoteMacCapture [OPTIONS]

    Options:
      --width <u32>                 Output frame width (0 = native display width, default: 0)
      --height <u32>                Output frame height (0 = native display height, default: 0)
      --scale-percent <u32>         Scale native display resolution (50..100, default: 100)
      --fps <u32>                   Target frame rate (default: 60)
      --pixel-format <nv12|bgra8>   Output pixel layout for raw QMMC mode (default: nv12)
      --display-id <u32>            CGDirectDisplayID to capture (default: primary display)
      --window-id <u32>             CGWindowID for single-window Seamless Apps capture (macOS 14.2+)
      --find-window <query>         Locate an app window by bundle ID or app name (JSON)
      --exclude-window-id <u32,...> Exclude specific CGWindowID(s) during --find-window queries
      --check-app <query>           Report whether an app is running and its window count (JSON)
      --terminate-app-pid <i32>     Politely quit an app PID via NSRunningApplication.terminate (JSON)
      --frames <u64>                Stop after N frames (0 = continuous, default: 0)
      --hide-cursor                 Omit host cursor from captured frames (for 0ms local client cursor)
      --fit-height-ultrawide        Preserve vertical height (up to 3840w) on >=2.1:1 ultrawide displays
      --audio                       Capture host audio via ScreenCaptureKit and stream Opus QMEA packets
      --encode                      Encode directly with VideoToolbox and stream QMEH packets
      --codec <auto|hevc|h264>      Video codec for --encode mode (default: hevc)
      --bitrate-kbps <u32>          Target bitrate in kbps for --encode mode (default: 15000)
      --gop-size <u32>              Maximum keyframe interval in frames for --encode mode (default: 120)
      --probe-json                  Inspect macOS permissions/displays and emit sanitized JSON
      --probe-frames <u32>          Frames to capture during --probe-json (default: 3)
      --self-test                   Run deterministic offline self-test and exit
      -h, --help                    Show this help text
    """

    /// Parses CLI arguments excluding `argv[0]`.
    public static func parse(_ arguments: [String]) throws -> MacCaptureCliOptions {
        var options = MacCaptureCliOptions()
        var index = 0

        func splitFlagAndInlineValue(_ token: String) -> (String, String?) {
            guard let eq = token.firstIndex(of: "=") else {
                return (token, nil)
            }
            let flag = String(token[..<eq])
            let value = String(token[token.index(after: eq)...])
            return (flag, value)
        }

        func requireValue(flag: String, inline: String?) throws -> String {
            if let inline {
                return inline
            }
            guard index + 1 < arguments.count else {
                throw MacCaptureCliParseError.missingValue(flag)
            }
            index += 1
            return arguments[index]
        }

        while index < arguments.count {
            let token = arguments[index]
            let (flag, inlineValue) = splitFlagAndInlineValue(token)

            switch flag {
            case "--width":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.width = parsed

            case "--height":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.height = parsed

            case "--scale-percent":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw), (50...100).contains(parsed) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.scalePercent = parsed

            case "--fps":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw), parsed > 0 else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.fps = parsed

            case "--pixel-format":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = MacCapturePixelFormat(cliValue: raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.pixelFormat = parsed

            case "--display-id":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.displayId = parsed

            case "--window-id":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw), parsed > 0 else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.windowId = parsed

            case "--find-window":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !trimmed.isEmpty else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.findWindow = trimmed

            case "--check-app":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !trimmed.isEmpty else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.checkApp = trimmed

            case "--terminate-app-pid":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = Int32(raw), parsed > 0 else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.terminateAppPid = parsed

            case "--exclude-window-id":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                let parts = raw.split(separator: ",", omittingEmptySubsequences: false)
                guard !parts.isEmpty else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                for part in parts {
                    let piece = part.trimmingCharacters(in: .whitespacesAndNewlines)
                    guard let parsed = UInt32(piece), parsed > 0 else {
                        throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                    }
                    options.excludeWindowIds.insert(parsed)
                }

            case "--frames":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt64(raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.frames = parsed

            case "--probe-frames":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.probeFrames = parsed

            case "--hide-cursor":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.hideCursor = true

            case "--fit-height-ultrawide":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.fitHeightUltrawide = true

            case "--audio":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.captureAudio = true

            case "--encode":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.encode = true

            case "--codec":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = MacCaptureVideoCodec(cliValue: raw) else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.codec = parsed

            case "--bitrate-kbps":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw), parsed > 0 else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.bitrateKbps = parsed

            case "--gop-size":
                let raw = try requireValue(flag: flag, inline: inlineValue)
                guard let parsed = UInt32(raw), parsed > 0 else {
                    throw MacCaptureCliParseError.invalidValue(option: flag, value: raw)
                }
                options.gopSize = parsed

            case "--probe-json":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.probeJson = true

            case "--self-test":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.selfTest = true

            case "-h", "--help":
                guard inlineValue == nil else {
                    throw MacCaptureCliParseError.unknownOption(token)
                }
                options.showHelp = true

            default:
                if token.hasPrefix("-") {
                    throw MacCaptureCliParseError.unknownOption(token)
                } else {
                    throw MacCaptureCliParseError.unexpectedArgument(token)
                }
            }

            index += 1
        }

        return options
    }
}
