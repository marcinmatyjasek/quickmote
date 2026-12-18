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
            "--probe-frames=2",
        ])

        XCTAssertEqual(options.width, 2560)
        XCTAssertEqual(options.height, 1440)
        XCTAssertEqual(options.scalePercent, 50)
        XCTAssertEqual(options.fps, 60)
        XCTAssertEqual(options.pixelFormat, .nv12)
        XCTAssertEqual(options.displayId, 1)
        XCTAssertEqual(options.frames, 10)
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
    }
}
