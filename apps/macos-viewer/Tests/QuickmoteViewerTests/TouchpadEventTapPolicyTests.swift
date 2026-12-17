import XCTest
@testable import QuickmoteViewerCore

final class TouchpadEventTapPolicyTests: XCTestCase {
    private func activeInput(
        eventTypeRaw: UInt32 = TouchpadEventTapPolicy.gestureEventTypeRaw,
        hasNSEvent: Bool = true,
        subtypeRaw: Int16 = 0,
        indirectTouchCount: Int = 0,
        touchingCount: Int = 0,
        isMultitouchActive: Bool = false,
        windowIsKey: Bool = true,
        inputEnabled: Bool = true,
        inputCaptureActive: Bool = true,
        touchpadPassthroughEnabled: Bool = true,
        isFullscreen: Bool = false,
        pointerInsideWindow: Bool = true
    ) -> TouchpadTapEventInput {
        TouchpadTapEventInput(
            eventTypeRaw: eventTypeRaw,
            hasNSEvent: hasNSEvent,
            subtypeRaw: subtypeRaw,
            indirectTouchCount: indirectTouchCount,
            touchingCount: touchingCount,
            isMultitouchActive: isMultitouchActive,
            windowIsKey: windowIsKey,
            inputEnabled: inputEnabled,
            inputCaptureActive: inputCaptureActive,
            touchpadPassthroughEnabled: touchpadPassthroughEnabled,
            isFullscreen: isFullscreen,
            pointerInsideWindow: pointerInsideWindow
        )
    }

    func testPassesThroughWhenViewerInactiveOrPointerOutside() {
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(windowIsKey: false)),
            .passThrough
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(inputEnabled: false)),
            .passThrough
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(inputCaptureActive: false)),
            .passThrough
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(isFullscreen: false, pointerInsideWindow: false)),
            .passThrough
        )
    }

    func testFullscreenInterceptsEvenWhenPointerCheckIsFalse() {
        let decision = TouchpadEventTapPolicy.decide(
            activeInput(
                eventTypeRaw: TouchpadEventTapPolicy.gestureEventTypeRaw,
                hasNSEvent: false,
                isFullscreen: true,
                pointerInsideWindow: false
            )
        )
        XCTAssertEqual(decision, .consumeOnly)
    }

    func testNativePassthroughConsumesHighLevelSystemGesturesAndQuickLook() {
        let consumedTypes: [UInt32] = [
            TouchpadEventTapPolicy.rotateEventTypeRaw,
            TouchpadEventTapPolicy.beginGestureEventTypeRaw,
            TouchpadEventTapPolicy.endGestureEventTypeRaw,
            TouchpadEventTapPolicy.magnifyEventTypeRaw,
            TouchpadEventTapPolicy.swipeEventTypeRaw,
            TouchpadEventTapPolicy.quickLookEventTypeRaw,
        ]
        for rawType in consumedTypes {
            XCTAssertEqual(
                TouchpadEventTapPolicy.decide(activeInput(eventTypeRaw: rawType)),
                .consumeOnly,
                "Expected raw event type \(rawType) to be consumed in passthrough mode"
            )
        }
        // Smart magnify stays pass-through so the local monitor translates it to Ctrl+0 and consumes it.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(eventTypeRaw: TouchpadEventTapPolicy.smartMagnifyEventTypeRaw)),
            .passThrough
        )
    }

    func testNativePassthroughSwallowsPrivateDockAndMissionControlGestureEvents() {
        // Nil NSEvent conversion -> private Dock/Spaces event.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(hasNSEvent: false)),
            .consumeOnly
        )
        // Non-zero subtype (e.g. DockSwipe / Mission Control fluid swipe) must be swallowed even with touches.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(subtypeRaw: 6, indirectTouchCount: 1, touchingCount: 1)),
            .consumeOnly
        )
        // Empty indirect touches on type 29 -> private WindowServer/Dock gesture event.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(indirectTouchCount: 0, touchingCount: 0)),
            .consumeOnly
        )
    }

    func testNativePassthroughForwardsMultitouchAndLiftsCleanlyWhilePreservingSingleFingerCursor() {
        // 3-finger gesture frame -> forward to Linux & swallow from macOS.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(indirectTouchCount: 3, touchingCount: 3)),
            .forwardTouchesAndConsume
        )
        // 2-finger gesture frame -> forward to Linux & swallow from macOS.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(activeInput(indirectTouchCount: 2, touchingCount: 2)),
            .forwardTouchesAndConsume
        )
        // Transition from multitouch down to 1 finger -> emit clean lift & swallow.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(indirectTouchCount: 1, touchingCount: 1, isMultitouchActive: true)
            ),
            .forwardTouchesAndConsume
        )
        // Plain 1-finger movement when no multitouch is active -> pass through to macOS cursor.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(indirectTouchCount: 1, touchingCount: 1, isMultitouchActive: false)
            ),
            .passThrough
        )
    }

    func testFallbackModeStillBlocksMacOsDockAndSpacesGesturesWhilePreservingLocalMonitorGestures() {
        // Private Dock/Spaces fluid swipe events must still be blocked when touchpad passthrough is off.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(hasNSEvent: false, touchpadPassthroughEnabled: false)
            ),
            .consumeOnly
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(subtypeRaw: 6, indirectTouchCount: 3, touchingCount: 3, touchpadPassthroughEnabled: false)
            ),
            .consumeOnly
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(indirectTouchCount: 0, touchingCount: 0, touchpadPassthroughEnabled: false)
            ),
            .consumeOnly
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(
                    eventTypeRaw: TouchpadEventTapPolicy.quickLookEventTypeRaw,
                    touchpadPassthroughEnabled: false
                )
            ),
            .consumeOnly
        )

        // Magnify and swipe pass through to the local monitor so TrackpadGestureTranslator translates them.
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(
                    eventTypeRaw: TouchpadEventTapPolicy.magnifyEventTypeRaw,
                    touchpadPassthroughEnabled: false
                )
            ),
            .passThrough
        )
        XCTAssertEqual(
            TouchpadEventTapPolicy.decide(
                activeInput(
                    eventTypeRaw: TouchpadEventTapPolicy.swipeEventTypeRaw,
                    touchpadPassthroughEnabled: false
                )
            ),
            .passThrough
        )
    }

    func testGestureEventMaskIncludesAllRequiredGestureTypesAndQuickLook() {
        let mask = TouchpadEventTapPolicy.gestureEventMask
        let requiredTypes: [UInt32] = [
            TouchpadEventTapPolicy.rotateEventTypeRaw,
            TouchpadEventTapPolicy.beginGestureEventTypeRaw,
            TouchpadEventTapPolicy.endGestureEventTypeRaw,
            TouchpadEventTapPolicy.gestureEventTypeRaw,
            TouchpadEventTapPolicy.magnifyEventTypeRaw,
            TouchpadEventTapPolicy.swipeEventTypeRaw,
            TouchpadEventTapPolicy.quickLookEventTypeRaw,
        ]
        for rawType in requiredTypes {
            XCTAssertNotEqual(
                mask & (UInt64(1) << UInt64(rawType)),
                0,
                "Expected gestureEventMask to include raw type \(rawType)"
            )
        }
    }

    func testGestureInterceptionStateBlockingSemantics() {
        XCTAssertFalse(GestureInterceptionState.unavailable.isBlockingMacOsGestures)
        XCTAssertTrue(GestureInterceptionState.sessionTap.isBlockingMacOsGestures)
        XCTAssertTrue(GestureInterceptionState.hidTap.isBlockingMacOsGestures)
    }
}
