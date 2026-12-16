import QuickmoteViewerCore
import XCTest

final class TrackpadGestureTranslatorTests: XCTestCase {
    func testPinchAccumulatesAndEmitsCtrlScrollZoomInAndOutWithCleanRelease() {
        var translator = TrackpadGestureTranslator()

        // Below threshold -> no actions yet, Ctrl not pressed.
        XCTAssertTrue(translator.handleMagnify(magnification: 0.03, phase: .began).isEmpty)
        XCTAssertFalse(translator.isPinchCtrlHeld)

        // Crossing +0.08 -> presses Ctrl once and emits positive zoom-in scroll.
        let zoomIn = translator.handleMagnify(magnification: 0.06, phase: .changed)
        XCTAssertTrue(translator.isPinchCtrlHeld)
        XCTAssertEqual(
            zoomIn,
            [
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.control,
                    state: .pressed,
                    modifiers: .control
                ),
                .scroll(dx120: 0, dy120: TrackpadGestureTranslator.zoomScrollStepUnits),
            ]
        )

        // Reversing direction resets remainder and emits zoom-out scroll without re-pressing Ctrl.
        let zoomOut = translator.handleMagnify(magnification: -0.17, phase: .changed)
        XCTAssertTrue(translator.isPinchCtrlHeld)
        XCTAssertEqual(
            zoomOut,
            [
                .scroll(dx120: 0, dy120: -2 * TrackpadGestureTranslator.zoomScrollStepUnits),
            ]
        )

        // Gesture end releases synthetic Ctrl cleanly.
        let ended = translator.handleMagnify(magnification: 0.0, phase: .ended)
        XCTAssertFalse(translator.isPinchCtrlHeld)
        XCTAssertEqual(
            ended,
            [
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.control,
                    state: .released,
                    modifiers: []
                ),
            ]
        )
    }

    func testCancelActiveGesturesReleasesHeldPinchCtrl() {
        var translator = TrackpadGestureTranslator()

        let actions = translator.handleMagnify(magnification: 0.10, phase: .began)
        XCTAssertEqual(actions.count, 2)
        XCTAssertTrue(translator.isPinchCtrlHeld)

        let cancelled = translator.cancelActiveGestures()
        XCTAssertFalse(translator.isPinchCtrlHeld)
        XCTAssertEqual(
            cancelled,
            [
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.control,
                    state: .released,
                    modifiers: []
                ),
            ]
        )

        // Idempotent once released.
        XCTAssertTrue(translator.cancelActiveGestures().isEmpty)
    }

    func testSmartMagnifyEmitsCtrlZeroResetSequence() {
        var translator = TrackpadGestureTranslator()

        let actions = translator.handleSmartMagnify()
        XCTAssertEqual(
            actions,
            [
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.control,
                    state: .pressed,
                    modifiers: .control
                ),
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.ansi0,
                    state: .pressed,
                    modifiers: .control
                ),
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.ansi0,
                    state: .released,
                    modifiers: .control
                ),
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.control,
                    state: .released,
                    modifiers: []
                ),
            ]
        )
    }

    func testThreeFingerSwipesMapToGnomeOverviewWorkspacesAndOptionBrowserNav() {
        var translator = TrackpadGestureTranslator()

        // Vertical swipe -> standalone Super tap (GNOME Activities Overview).
        XCTAssertEqual(
            translator.handleSwipe(deltaX: 0.0, deltaY: 1.0),
            [
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.command,
                    state: .pressed,
                    modifiers: .command
                ),
                .key(
                    macKeycode: TrackpadGestureTranslator.MacKeycode.command,
                    state: .released,
                    modifiers: []
                ),
            ]
        )

        // Horizontal swipe left -> Ctrl+Alt+Right (next GNOME workspace).
        let ctrlAlt: InputModifiers = [.control, .option]
        XCTAssertEqual(
            translator.handleSwipe(deltaX: -1.0, deltaY: 0.0),
            [
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.control, state: .pressed, modifiers: .control),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.option, state: .pressed, modifiers: ctrlAlt),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.rightArrow, state: .pressed, modifiers: ctrlAlt),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.rightArrow, state: .released, modifiers: ctrlAlt),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.option, state: .released, modifiers: .control),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.control, state: .released, modifiers: []),
            ]
        )

        // Option + horizontal swipe right -> Alt+Left (browser Back).
        XCTAssertEqual(
            translator.handleSwipe(deltaX: 1.0, deltaY: 0.0, optionHeld: true),
            [
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.option, state: .pressed, modifiers: .option),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.leftArrow, state: .pressed, modifiers: .option),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.leftArrow, state: .released, modifiers: .option),
                .key(macKeycode: TrackpadGestureTranslator.MacKeycode.option, state: .released, modifiers: []),
            ]
        )
    }
}
