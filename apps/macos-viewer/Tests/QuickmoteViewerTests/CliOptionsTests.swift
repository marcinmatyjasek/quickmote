import XCTest
@testable import QuickmoteViewerCore

final class CliOptionsTests: XCTestCase {
    func testDefaultsWhenNoArgumentsProvided() throws {
        let options = try ViewerCliOptions.parse([])

        XCTAssertEqual(options.language, .en)
        XCTAssertNil(options.windowTitle)
        XCTAssertTrue(options.hudVisible)
        XCTAssertFalse(options.enableInput)
        XCTAssertEqual(options.inputModeLabel, "auto-translate")
        XCTAssertFalse(options.touchpadPassthrough)
        XCTAssertFalse(options.selfTest)
        XCTAssertFalse(options.showHelp)
        XCTAssertFalse(options.showVersion)
    }

    func testParsesAllSupportedFlags() throws {
        let options = try ViewerCliOptions.parse([
            "--lang", "pl",
            "--title", "Office Linux Desktop",
            "--hud", "off",
            "--enable-input",
            "--input-mode", "physical",
            "--touchpad-passthrough",
            "--self-test",
        ])

        XCTAssertEqual(options.language, .pl)
        XCTAssertEqual(options.windowTitle, "Office Linux Desktop")
        XCTAssertFalse(options.hudVisible)
        XCTAssertTrue(options.enableInput)
        XCTAssertEqual(options.inputModeLabel, "physical")
        XCTAssertTrue(options.touchpadPassthrough)
        XCTAssertTrue(options.selfTest)
    }

    func testParsesEqualsSyntaxAndShortHelpVersionFlags() throws {
        let opts1 = try ViewerCliOptions.parse([
            "--lang=pl",
            "--hud=on",
            "--title=Session 1",
            "--enable-input",
            "--input-mode=auto-translate",
        ])
        XCTAssertEqual(opts1.language, .pl)
        XCTAssertTrue(opts1.hudVisible)
        XCTAssertEqual(opts1.windowTitle, "Session 1")
        XCTAssertTrue(opts1.enableInput)
        XCTAssertEqual(opts1.inputModeLabel, "auto-translate")

        let helpOpts = try ViewerCliOptions.parse(["--help"])
        XCTAssertTrue(helpOpts.showHelp)

        let shortHelpOpts = try ViewerCliOptions.parse(["-h"])
        XCTAssertTrue(shortHelpOpts.showHelp)

        let versionOpts = try ViewerCliOptions.parse(["--version"])
        XCTAssertTrue(versionOpts.showVersion)

        let shortVersionOpts = try ViewerCliOptions.parse(["-V"])
        XCTAssertTrue(shortVersionOpts.showVersion)
    }

    func testRejectsInvalidFlagsAndMissingValues() {
        XCTAssertThrowsError(try ViewerCliOptions.parse(["--unknown"])) { error in
            XCTAssertEqual(error as? CliParseError, .unknownOption("--unknown"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--lang"])) { error in
            XCTAssertEqual(error as? CliParseError, .missingValue("--lang"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--lang", "fr"])) { error in
            XCTAssertEqual(error as? CliParseError, .invalidLanguage("fr"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--hud", "maybe"])) { error in
            XCTAssertEqual(error as? CliParseError, .invalidHudMode("maybe"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--input-mode"])) { error in
            XCTAssertEqual(error as? CliParseError, .missingValue("--input-mode"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--input-mode", "raw"])) { error in
            XCTAssertEqual(error as? CliParseError, .invalidInputMode("raw"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--enable-input=true"])) { error in
            XCTAssertEqual(error as? CliParseError, .unknownOption("--enable-input=true"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--touchpad-passthrough=true"])) { error in
            XCTAssertEqual(error as? CliParseError, .unknownOption("--touchpad-passthrough=true"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["--title"])) { error in
            XCTAssertEqual(error as? CliParseError, .missingValue("--title"))
        }

        XCTAssertThrowsError(try ViewerCliOptions.parse(["positional"])) { error in
            XCTAssertEqual(error as? CliParseError, .unexpectedArgument("positional"))
        }
    }

    func testUsageTextDocumentsAllFlags() {
        let usage = ViewerCliOptions.usageText
        XCTAssertTrue(usage.contains("--lang"))
        XCTAssertTrue(usage.contains("--title"))
        XCTAssertTrue(usage.contains("--hud"))
        XCTAssertTrue(usage.contains("--enable-input"))
        XCTAssertTrue(usage.contains("--input-mode"))
        XCTAssertTrue(usage.contains("--touchpad-passthrough"))
        XCTAssertTrue(usage.contains("--self-test"))
        XCTAssertTrue(usage.contains("--help"))
        XCTAssertTrue(usage.contains("--version"))
    }
}
