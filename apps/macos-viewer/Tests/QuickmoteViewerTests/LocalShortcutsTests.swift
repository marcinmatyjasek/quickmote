import XCTest
@testable import QuickmoteViewerCore

final class LocalShortcutsTests: XCTestCase {
    func testDefaultCtrlOptionShortcutsMatchRegardlessOfCaptureState() {
        let profile = LocalShortcutProfile.default
        let ctrlOpt: InputModifiers = [.control, .option]

        for captureActive in [true, false] {
            XCTAssertEqual(
                profile.match(key: "d", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .toggleDiagnostics
            )
            XCTAssertEqual(
                profile.match(key: "D", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .toggleDiagnostics
            )
            XCTAssertEqual(
                profile.match(key: "escape", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .releaseKeyboardCapture
            )
            XCTAssertEqual(
                profile.match(key: "\u{1B}", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .releaseKeyboardCapture
            )
            XCTAssertEqual(
                profile.match(key: "f", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .toggleFullscreen
            )
            XCTAssertEqual(
                profile.match(key: "l", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .toggleLanguage
            )
            XCTAssertEqual(
                profile.match(key: "q", modifiers: ctrlOpt, inputCaptureActive: captureActive),
                .endSession
            )
        }
    }

    func testPlainDIsNotInterceptedDuringActiveCaptureButWorksWhenReleased() {
        let profile = LocalShortcutProfile.default

        // Active capture: plain 'd' and Shift+'D' must go to remote desktop!
        XCTAssertNil(profile.match(key: "d", modifiers: [], inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "D", modifiers: [.shift], inputCaptureActive: true))

        // Released/inactive capture: plain 'd' and Shift+'D' toggle diagnostics.
        XCTAssertEqual(
            profile.match(key: "d", modifiers: [], inputCaptureActive: false),
            .toggleDiagnostics
        )
        XCTAssertEqual(
            profile.match(key: "D", modifiers: [.shift], inputCaptureActive: false),
            .toggleDiagnostics
        )
    }

    func testRemoteTerminalAndPolishDiacriticKeysAreNeverIntercepted() {
        let profile = LocalShortcutProfile.default

        // Terminal Ctrl+C, Ctrl+D, Ctrl+L, Ctrl+Z must never be intercepted!
        XCTAssertNil(profile.match(key: "c", modifiers: [.control], inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "d", modifiers: [.control], inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "l", modifiers: [.control], inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "q", modifiers: [.control], inputCaptureActive: true))

        // Polish Right Option (AltGr) diacritics (e.g. RightOption+L -> ł, RightOption+A -> ą)
        let altGr: InputModifiers = [.option, .rightOption]
        XCTAssertNil(profile.match(key: "l", modifiers: altGr, inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "a", modifiers: altGr, inputCaptureActive: true))
        XCTAssertNil(profile.match(key: "d", modifiers: altGr, inputCaptureActive: true))

        // Plain Escape goes to remote (e.g. Vim) while capture is active!
        XCTAssertNil(profile.match(key: "escape", modifiers: [], inputCaptureActive: true))
    }

    func testCustomBindingOverridesReplaceDefaultActionMapping() {
        let custom = LocalShortcutProfile.default.withOverride(
            action: .toggleFullscreen,
            binding: ShortcutBinding(key: "return", modifiers: [.command, .option])
        )

        // Old binding no longer matches
        XCTAssertNil(
            custom.match(key: "f", modifiers: [.control, .option], inputCaptureActive: true)
        )
        // New custom binding matches
        XCTAssertEqual(
            custom.match(key: "return", modifiers: [.command, .option], inputCaptureActive: true),
            .toggleFullscreen
        )
        XCTAssertEqual(
            custom.binding(for: .toggleFullscreen),
            ShortcutBinding(key: "return", modifiers: [.command, .option])
        )
        // Other bindings remain intact
        XCTAssertEqual(
            custom.match(key: "q", modifiers: [.control, .option], inputCaptureActive: true),
            .endSession
        )
    }
}
