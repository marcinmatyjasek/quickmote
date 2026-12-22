import AppKit
import Combine
import QuickmoteViewerCore
import XCTest
@testable import QuickmoteViewerUI

final class ViewerWindowTests: XCTestCase {
    @MainActor
    func testFrameNotificationWaitsForRenderAndCanRearmAfterRetry() {
        let controller = ViewerSessionWindowController(options: ViewerCliOptions(language: .en))
        defer { controller.cleanup() }
        var count = 0
        controller.onNextFrame { count += 1 }
        XCTAssertEqual(count, 0)
        controller.state.recordRenderCommit(durationUs: 1)
        controller.state.recordRenderCommit(durationUs: 1)
        XCTAssertEqual(count, 1)
        controller.onNextFrame { count += 1 }
        controller.state.recordRenderCommit(durationUs: 1)
        XCTAssertEqual(count, 2)
    }

    @MainActor
    func testGesturePipeForwardsContactsAndOneSwipeWithoutNativeSupport() async throws {
        let pipe = Pipe()
        let fd = pipe.fileHandleForReading.fileDescriptor
        XCTAssertEqual(fcntl(fd, F_SETFL, O_NONBLOCK), 0)
        let controller = ViewerSessionWindowController(
            options: ViewerCliOptions(language: .pl, enableInput: true, touchpadPassthrough: true),
            inputWriteHandle: pipe.fileHandleForWriting
        )
        defer { controller.cleanup() }
        func move(_ count: Int, _ y: Double) {
            controller.handleTrackpadTouches((0..<count).map {
                RawTrackpadTouch(id: $0, normalizedX: 0.2 * Double($0 + 1), normalizedY: y)
            })
        }

        controller.captureGestures = false
        XCTAssertEqual(controller.state.gestureStatus, controller.state.strings.gesturesDisabled)
        XCTAssertNil(controller.missingGesturePermission)
        move(3, 0.2)
        move(0, 0)
        controller.captureGestures = true
        XCTAssertNotEqual(controller.state.gestureInterception, .disabled)
        move(3, 0.4)
        move(4, 0.6)
        controller.applyNegotiatedFeatures(inputEnabled: true, touchpadPassthrough: false, showLocalCursor: false)
        move(2, 0.2)
        move(3, 0.3)
        move(3, 0.5)
        move(3, 0.7)
        move(0, 0)
        controller.toggleInputCapture()
        move(4, 0.2)
        move(4, 0.6)
        XCTAssertEqual(controller.state.gestureStatus, controller.state.strings.inputReleased)

        var decoder = InputPipeDecoder()
        var messages: [InputPipeMessage] = []
        var buffer = [UInt8](repeating: 0, count: 4096)
        for _ in 0..<100 {
            let count = Darwin.read(fd, &buffer, buffer.count)
            if count > 0 {
                messages += try decoder.append(Data(buffer.prefix(count)))
                if messages.count >= 6 { break }
            }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTAssertEqual(messages.count, 6)
        XCTAssertEqual(messages.compactMap { message -> Int? in
            if case .touchpadFrame(let contacts, _) = message { return contacts.count }
            return nil
        }, [3, 4, 0])
        XCTAssertEqual(messages.compactMap { message -> InputKeyState? in
            if case .key(let key, let phase, _, _, _) = message {
                XCTAssertEqual(key, TrackpadGestureTranslator.MacKeycode.command)
                return phase
            }
            return nil
        }, [.pressed, .released])
        guard case .releaseAll = messages.last else { return XCTFail("Missing release after capture stopped") }
    }

    @MainActor
    func testGestureDiagnosticsSeparateHostSupportFromMacAccess() async {
        for language in ViewerLanguage.allCases {
            let state = ViewerState(options: ViewerCliOptions(language: language, enableInput: true))
            state.touchpadPassthroughEnabled = false
            state.gestureInterception = .disabled
            XCTAssertEqual(state.gestureStatus, state.strings.gesturesDisabled)
            state.gestureInterception = .unavailable
            XCTAssertTrue(state.gestureStatus.contains(state.strings.gesturesShortcuts))
            XCTAssertTrue(state.gestureStatus.contains(state.strings.gesturesUnavailable))
            state.gestureInterception = .needsPermission(.inputMonitoring)
            XCTAssertTrue(state.gestureStatus.contains(state.strings.gesturesSharedNeedsMonitoring))
            state.touchpadPassthroughEnabled = true
            state.gestureInterception = .sessionTap
            XCTAssertTrue(state.gestureStatus.contains("Multitouch"))
            XCTAssertTrue(state.gestureStatus.contains(state.strings.gesturesExclusiveSession))
        }
    }

    @MainActor
    func testRemoteDesktopReceivesTopEdgeClicks() async throws {
        _ = NSApplication.shared
        let video = Pipe()
        let input = Pipe()
        let state = ViewerState(
            options: ViewerCliOptions(language: .pl, hudVisible: false, enableInput: true),
            videoReadHandle: video.fileHandleForReading,
            inputWriteHandle: input.fileHandleForWriting
        )
        defer {
            state.stopPipeReader()
            try? video.fileHandleForWriting.close()
        }

        // Exercise the real video surface without opening a session or installing event taps.
        let frameReady = expectation(description: "First frame presented")
        let observation = state.$hasActiveFrame.first(where: { $0 }).sink { _ in frameReady.fulfill() }
        state.startPipeReader()
        let frame = VideoFramePacket(
            sequence: 1, width: 16, height: 10, captureToDecodeUs: 1,
            bgraData: Data(repeating: 255, count: 16 * 10 * 4)
        )
        try video.fileHandleForWriting.write(contentsOf: PipeMessageEncoder.encode(.frame(frame)))
        await fulfillment(of: [frameReady], timeout: 2)
        observation.cancel()

        let window = ViewerSessionWindowController.makeWindow(state: state)
        let content = try XCTUnwrap(window.contentView)
        let parent = try XCTUnwrap(content.superview)
        for width in [640.0, 960.0, 1280.0] {
            let height = width * 10 / 16
            window.setContentSize(NSSize(width: width, height: height))
            for showHud in [false, true] {
                state.hudVisible = showHud
                content.layoutSubtreeIfNeeded()

                // The system owns the window's resize border. Check the content itself at
                // both outermost columns and the entire window at the old overlay positions.
                for x in [0.5, width - 0.5] {
                    let point = NSPoint(x: x, y: height - 0.5)
                    XCTAssertTrue(content.hitTest(parent.convert(point, from: nil)) is VideoLayerNSView)
                }
                let points = [
                    NSPoint(x: width / 2, y: height - 0.5),
                    NSPoint(x: width - 12, y: height - 16),
                    NSPoint(x: 77, y: height - 55),
                ]
                for point in points {
                    let hit = parent.hitTest(parent.convert(point, from: nil))
                    let surface = try XCTUnwrap(hit as? VideoLayerNSView, "Intercepted at \(point)")
                    XCTAssertEqual(surface.convert(surface.bounds, to: nil), window.contentLayoutRect)
                    let before = state.inputEventsEmitted
                    let click = try XCTUnwrap(NSEvent.mouseEvent(
                        with: .leftMouseDown, location: point, modifierFlags: [], timestamp: 0,
                        windowNumber: window.windowNumber, context: nil, eventNumber: 1,
                        clickCount: 1, pressure: 1
                    ))
                    surface.mouseDown(with: click)
                    XCTAssertEqual(state.inputEventsEmitted, before + 1)
                }
            }
        }
    }

    @MainActor
    func testSessionControlsStayInTheNativeTitlebar() async throws {
        _ = NSApplication.shared
        for language in ViewerLanguage.allCases {
            let state = ViewerState(options: ViewerCliOptions(language: language, enableInput: false))
            let window = ViewerSessionWindowController.makeWindow(state: state)
            window.setContentSize(NSSize(width: 640, height: 360))
            window.contentView?.layoutSubtreeIfNeeded()
            let accessory = try XCTUnwrap(window.titlebarAccessoryViewControllers.first)
            XCTAssertEqual(accessory.layoutAttribute, .trailing)
            let bar = accessory.view.convert(accessory.view.bounds, to: nil)
            XCTAssertGreaterThan(bar.width, 0)
            XCTAssertGreaterThan(bar.height, 0)
            XCTAssertGreaterThanOrEqual(bar.minY, window.contentLayoutRect.maxY)
            XCTAssertFalse(window.styleMask.contains(.fullSizeContentView))
        }
    }
}
