import XCTest
@testable import QuickmoteViewerCore

final class LocalizationTests: XCTestCase {
    func testEnglishStringsProvideAllRequiredLabels() {
        let strings = LocalizedStrings.forLanguage(.en)

        XCTAssertEqual(strings.windowTitle, "Quickmote Viewer")
        XCTAssertFalse(strings.waitingForVideoStream.isEmpty)
        XCTAssertFalse(strings.streamEnded.isEmpty)
        XCTAssertFalse(strings.resolution.isEmpty)
        XCTAssertFalse(strings.frameRate.isEmpty)
        XCTAssertFalse(strings.codec.isEmpty)
        XCTAssertFalse(strings.decoderBackend.isEmpty)
        XCTAssertFalse(strings.hardwareAcceleration.isEmpty)
        XCTAssertEqual(strings.yes, "Yes")
        XCTAssertEqual(strings.no, "No")
        XCTAssertFalse(strings.bitrate.isEmpty)
        XCTAssertFalse(strings.networkPath.isEmpty)
        XCTAssertFalse(strings.rtt.isEmpty)
        XCTAssertFalse(strings.droppedFrames.isEmpty)
        XCTAssertFalse(strings.captureLatency.isEmpty)
        XCTAssertFalse(strings.encodeLatency.isEmpty)
        XCTAssertFalse(strings.decodeLatency.isEmpty)
        XCTAssertFalse(strings.renderLatency.isEmpty)
        XCTAssertFalse(strings.renderedFrames.isEmpty)
        XCTAssertTrue(strings.toggleDiagnosticsHint.contains("D"))
        XCTAssertEqual(strings.close, "Close")
        XCTAssertFalse(strings.inputControl.isEmpty)
        XCTAssertFalse(strings.inputActive.isEmpty)
        XCTAssertFalse(strings.inputReleased.isEmpty)
        XCTAssertFalse(strings.inputDisabled.isEmpty)
        XCTAssertFalse(strings.clickToDisplayLatency.isEmpty)
        XCTAssertFalse(strings.releaseCaptureHint.isEmpty)
        XCTAssertFalse(strings.captureKeyboard.isEmpty)
        XCTAssertFalse(strings.releaseKeyboard.isEmpty)
        XCTAssertFalse(strings.trackpadGesturesLabel.isEmpty)
        XCTAssertFalse(strings.gesturesExclusiveHid.isEmpty)
        XCTAssertFalse(strings.gesturesExclusiveSession.isEmpty)
        XCTAssertFalse(strings.gesturesSharedNeedsAccessibility.isEmpty)
        XCTAssertFalse(strings.gesturePermissionBannerText.isEmpty)
        XCTAssertFalse(strings.grantAccessibilityButton.isEmpty)
        XCTAssertFalse(strings.inputMonitoringButton.isEmpty)
    }

    func testPolishStringsProvideLocalizedLabelsAndYesNo() {
        let en = LocalizedStrings.forLanguage(.en)
        let pl = LocalizedStrings.forLanguage(.pl)

        XCTAssertEqual(pl.yes, "Tak")
        XCTAssertEqual(pl.no, "Nie")
        XCTAssertNotEqual(pl.waitingForVideoStream, en.waitingForVideoStream)
        XCTAssertNotEqual(pl.resolution, en.resolution)
        XCTAssertNotEqual(pl.hardwareAcceleration, en.hardwareAcceleration)
        XCTAssertNotEqual(pl.droppedFrames, en.droppedFrames)
        XCTAssertNotEqual(pl.close, en.close)
        XCTAssertNotEqual(pl.inputControl, en.inputControl)
        XCTAssertNotEqual(pl.inputActive, en.inputActive)
        XCTAssertNotEqual(pl.inputReleased, en.inputReleased)
        XCTAssertNotEqual(pl.inputDisabled, en.inputDisabled)
        XCTAssertNotEqual(pl.clickToDisplayLatency, en.clickToDisplayLatency)
        XCTAssertNotEqual(pl.releaseCaptureHint, en.releaseCaptureHint)
        XCTAssertNotEqual(pl.captureKeyboard, en.captureKeyboard)
        XCTAssertNotEqual(pl.releaseKeyboard, en.releaseKeyboard)
        XCTAssertNotEqual(pl.trackpadGesturesLabel, en.trackpadGesturesLabel)
        XCTAssertNotEqual(pl.gesturePermissionBannerText, en.gesturePermissionBannerText)
        XCTAssertNotEqual(pl.grantAccessibilityButton, en.grantAccessibilityButton)
        XCTAssertNotEqual(pl.inputMonitoringButton, en.inputMonitoringButton)
        XCTAssertTrue(pl.toggleDiagnosticsHint.contains("D"))
    }

    func testLanguageParsingAcceptsCaseInsensitiveEnAndPlAndRejectsUnknown() {
        XCTAssertEqual(ViewerLanguage.parse("en"), .en)
        XCTAssertEqual(ViewerLanguage.parse("EN"), .en)
        XCTAssertEqual(ViewerLanguage.parse("pl"), .pl)
        XCTAssertEqual(ViewerLanguage.parse("Pl"), .pl)
        XCTAssertNil(ViewerLanguage.parse("de"))
        XCTAssertNil(ViewerLanguage.parse(""))
    }

    func testBoolFormattingUsesLocalizedYesAndNo() {
        let en = LocalizedStrings.forLanguage(.en)
        let pl = LocalizedStrings.forLanguage(.pl)

        XCTAssertEqual(en.yesNo(true), "Yes")
        XCTAssertEqual(en.yesNo(false), "No")
        XCTAssertEqual(pl.yesNo(true), "Tak")
        XCTAssertEqual(pl.yesNo(false), "Nie")
    }
}
