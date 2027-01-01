import XCTest
@testable import QuickmoteMacCaptureCore

final class MacCaptureCliOptionsTests: XCTestCase {
    func testDefaultsWhenNoArgumentsProvided() throws {
        let options = try MacCaptureCliOptions.parse([])

        XCTAssertEqual(options.width, 0)
        XCTAssertEqual(options.height, 0)
        XCTAssertEqual(options.scalePercent, 100)
        XCTAssertEqual(options.fps, 60)
        XCTAssertEqual(options.pixelFormat, .nv12)
        XCTAssertNil(options.displayId)
        XCTAssertEqual(options.frames, 0)
        XCTAssertFalse(options.probeJson)
        XCTAssertEqual(options.probeFrames, 3)
        XCTAssertFalse(options.selfTest)
        XCTAssertFalse(options.captureAudio)
        XCTAssertFalse(options.encode)
        XCTAssertEqual(options.codec, .hevc)
        XCTAssertEqual(options.bitrateKbps, 15_000)
        XCTAssertEqual(options.gopSize, 120)
    }

    func testParsesAllSupportedFlags() throws {
        let options = try MacCaptureCliOptions.parse([
            "--width", "1920",
            "--height", "1080",
            "--scale-percent", "75",
            "--fps", "30",
            "--pixel-format", "bgra8",
            "--display-id", "69733248",
            "--frames", "120",
            "--audio",
            "--encode",
            "--codec", "h264",
            "--bitrate-kbps", "22000",
            "--gop-size", "90",
            "--probe-json",
            "--probe-frames", "5",
            "--self-test",
        ])

        XCTAssertEqual(options.width, 1920)
        XCTAssertEqual(options.height, 1080)
        XCTAssertEqual(options.scalePercent, 75)
        XCTAssertEqual(options.fps, 30)
        XCTAssertEqual(options.pixelFormat, .bgra8)
        XCTAssertEqual(options.displayId, 69_733_248)
        XCTAssertEqual(options.frames, 120)
        XCTAssertTrue(options.captureAudio)
        XCTAssertTrue(options.encode)
        XCTAssertEqual(options.codec, .h264)
        XCTAssertEqual(options.bitrateKbps, 22_000)
        XCTAssertEqual(options.gopSize, 90)
        XCTAssertTrue(options.probeJson)
        XCTAssertEqual(options.probeFrames, 5)
        XCTAssertTrue(options.selfTest)
    }

    func testParsesEqualsSyntax() throws {
        let options = try MacCaptureCliOptions.parse([
            "--width=2560",
            "--height=1440",
            "--scale-percent=50",
            "--fps=60",
            "--pixel-format=nv12",
            "--display-id=1",
            "--frames=10",
            "--encode",
            "--codec=auto",
            "--bitrate-kbps=18500",
            "--gop-size=60",
            "--probe-frames=2",
        ])

        XCTAssertEqual(options.width, 2560)
        XCTAssertEqual(options.height, 1440)
        XCTAssertEqual(options.scalePercent, 50)
        XCTAssertEqual(options.fps, 60)
        XCTAssertEqual(options.pixelFormat, .nv12)
        XCTAssertEqual(options.displayId, 1)
        XCTAssertEqual(options.frames, 10)
        XCTAssertTrue(options.encode)
        XCTAssertEqual(options.codec, .auto)
        XCTAssertEqual(options.bitrateKbps, 18_500)
        XCTAssertEqual(options.gopSize, 60)
        XCTAssertEqual(options.probeFrames, 2)
    }

    func testRejectsInvalidFlagsAndValues() {
        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--unknown"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .unknownOption("--unknown"))
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--fps", "0"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .invalidValue(option: "--fps", value: "0"))
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--pixel-format", "rgb24"])) { error in
            XCTAssertEqual(
                error as? MacCaptureCliParseError,
                .invalidValue(option: "--pixel-format", value: "rgb24")
            )
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--width"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .missingValue("--width"))
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["extra-arg"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .unexpectedArgument("extra-arg"))
        }

        for invalidScale in ["0", "49", "101", "abc"] {
            XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--scale-percent", invalidScale])) { error in
                XCTAssertEqual(
                    error as? MacCaptureCliParseError,
                    .invalidValue(option: "--scale-percent", value: invalidScale)
                )
            }
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--codec", "vp9"])) { error in
            XCTAssertEqual(
                error as? MacCaptureCliParseError,
                .invalidValue(option: "--codec", value: "vp9")
            )
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--bitrate-kbps", "0"])) { error in
            XCTAssertEqual(
                error as? MacCaptureCliParseError,
                .invalidValue(option: "--bitrate-kbps", value: "0")
            )
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--gop-size", "0"])) { error in
            XCTAssertEqual(
                error as? MacCaptureCliParseError,
                .invalidValue(option: "--gop-size", value: "0")
            )
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--encode=true"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .unknownOption("--encode=true"))
        }

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--audio=true"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .unknownOption("--audio=true"))
        }
    }

    func testParsesFindWindowAndWindowIdOptions() throws {
        let parsed = try MacCaptureCliOptions.parse([
            "--find-window", "com.apple.calculator",
            "--window-id", "42",
            "--exclude-window-id", "101,202",
            "--exclude-window-id=303",
        ])
        XCTAssertEqual(parsed.findWindow, "com.apple.calculator")
        XCTAssertEqual(parsed.windowId, 42)
        XCTAssertEqual(parsed.excludeWindowIds, [101, 202, 303])

        for invalid in ["0", "abc", "101,", ""] {
            XCTAssertThrowsError(
                try MacCaptureCliOptions.parse(["--exclude-window-id", invalid])
            ) { error in
                XCTAssertEqual(
                    error as? MacCaptureCliParseError,
                    .invalidValue(option: "--exclude-window-id", value: invalid)
                )
            }
        }
    }

    func testParsesFitHeightUltrawideFlag() throws {
        let defaults = try MacCaptureCliOptions.parse([])
        XCTAssertFalse(defaults.fitHeightUltrawide)

        let enabled = try MacCaptureCliOptions.parse(["--width", "1920", "--height", "1200", "--fit-height-ultrawide"])
        XCTAssertTrue(enabled.fitHeightUltrawide)

        XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--fit-height-ultrawide=true"])) { error in
            XCTAssertEqual(error as? MacCaptureCliParseError, .unknownOption("--fit-height-ultrawide=true"))
        }
    }

    func testParsesCheckAppAndTerminateAppPidFlags() throws {
        let check = try MacCaptureCliOptions.parse(["--check-app", "net.ankiweb.anki"])
        XCTAssertEqual(check.checkApp, "net.ankiweb.anki")
        XCTAssertNil(check.terminateAppPid)

        let term = try MacCaptureCliOptions.parse(["--terminate-app-pid", "4242"])
        XCTAssertEqual(term.terminateAppPid, 4242)
        XCTAssertNil(term.checkApp)

        for invalid in ["0", "-5", "abc"] {
            XCTAssertThrowsError(try MacCaptureCliOptions.parse(["--terminate-app-pid", invalid])) { error in
                XCTAssertEqual(
                    error as? MacCaptureCliParseError,
                    .invalidValue(option: "--terminate-app-pid", value: invalid)
                )
            }
        }
    }
}
