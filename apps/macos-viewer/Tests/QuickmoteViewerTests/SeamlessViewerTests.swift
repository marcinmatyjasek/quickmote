import AppKit
import CoreGraphics
import QuickmoteViewerCore
import XCTest
@testable import QuickmoteViewerUI

final class SeamlessViewerTests: XCTestCase {
    // MARK: - Reconnect Dimming Overlay & Fresh-Frame Brightness Restoration

    @MainActor
    func testReconnectDimmingBlocksInputAndClearsImmediatelyOnFreshMatchingFrame() {
        let pipe = Pipe()
        let state = ViewerState(
            options: ViewerCliOptions(
                language: .en,
                enableInput: true,
                isAppWindow: true,
                deviceBadge: "Studio Linux"
            ),
            inputWriteHandle: pipe.fileHandleForWriting
        )
        defer { state.stopPipeReader() }

        state.setExpectedWindowIdentity("win-42")
        XCTAssertEqual(state.reconnectState, .active)
        XCTAssertFalse(state.reconnectState.isDimmed)
        XCTAssertEqual(state.overlayDimmingOpacity, 0.0)

        // Simulate transient connection loss -> dims, blocks stale input, releases held keys
        let beforeEvents = state.inputEventsEmitted
        state.beginReconnecting(reason: "Network interrupted")
        XCTAssertEqual(state.reconnectState, .dimmedReconnecting(reason: "Network interrupted"))
        XCTAssertTrue(state.reconnectState.isDimmed)
        XCTAssertTrue(state.reconnectState.blocksInput)
        XCTAssertTrue(state.reconnectState.canCancel)
        XCTAssertGreaterThan(state.overlayDimmingOpacity, 0.0)
        // releaseAll was emitted
        XCTAssertEqual(state.inputEventsEmitted, beforeEvents + 1)

        // Pointer/key events while dimmed are blocked
        let countAfterRelease = state.inputEventsEmitted
        state.emitPointerMove(xNorm: 1000, yNorm: 1000)
        state.emitKeyEvent(macKeycode: 0, state: .pressed, modifiers: [], characters: "a")
        XCTAssertEqual(state.inputEventsEmitted, countAfterRelease)

        // Mismatched window identity frame does NOT clear dimming
        state.handleFreshFrame(windowIdentity: "win-999")
        XCTAssertTrue(state.reconnectState.isDimmed)

        // Matching fresh frame IMMEDIATELY clears dimming back to 100% brightness
        state.handleFreshFrame(windowIdentity: "win-42")
        XCTAssertEqual(state.reconnectState, .active)
        XCTAssertFalse(state.reconnectState.isDimmed)
        XCTAssertEqual(state.overlayDimmingOpacity, 0.0)
        XCTAssertFalse(state.reconnectState.blocksInput)
    }

    @MainActor
    func testTerminalOverlayStatesStopRetriesAndClearStaleFrame() {
        for terminalCase in ["locked", "revoked", "exited"] {
            let state = ViewerState(
                options: ViewerCliOptions(language: .pl, enableInput: true, isAppWindow: true)
            )
            defer { state.stopPipeReader() }

            switch terminalCase {
            case "locked":
                state.markHostLocked()
                XCTAssertEqual(state.reconnectState, .hostLocked)
            case "revoked":
                state.markRevoked()
                XCTAssertEqual(state.reconnectState, .revoked)
            default:
                state.markProcessExited()
                XCTAssertEqual(state.reconnectState, .processExited)
            }

            XCTAssertTrue(state.reconnectState.isDimmed)
            XCTAssertTrue(state.reconnectState.blocksInput)
            XCTAssertFalse(state.reconnectState.allowsRetry)
            XCTAssertNil(state.lastPresentedFrame)
            XCTAssertFalse(state.hasActiveFrame)

            // Fresh frames MUST NOT clear terminal revoked/locked/exited states
            state.handleFreshFrame(windowIdentity: nil)
            XCTAssertNotEqual(state.reconnectState, .active)
        }
    }

    @MainActor
    func testCancelReconnectInvokesClose() {
        let state = ViewerState(options: ViewerCliOptions(language: .en, isAppWindow: true))
        var closed = false
        state.onRequestClose = { closed = true }
        state.beginReconnecting(reason: "Timeout")
        state.cancelReconnect()
        XCTAssertTrue(closed)
    }

    // MARK: - Per-Window TrackpadTouchIdentityMapper Isolation

    @MainActor
    func testPerWindowTouchIdentityMapperIsolationPreventsCrossWindowReset() {
        let mapperA = TrackpadTouchIdentityMapper()
        let mapperB = TrackpadTouchIdentityMapper()

        let tokenA = NSObject()
        let tokenB = NSObject()

        let idA1 = mapperA.assignId(forIdentity: tokenA)
        let idB1 = mapperB.assignId(forIdentity: tokenB)
        XCTAssertGreaterThan(idA1, 0)

        // Resetting Window A (e.g. closing or defocusing it) MUST NOT affect Window B's active touches
        mapperA.reset()

        XCTAssertEqual(mapperB.existingId(forIdentity: tokenB), idB1)
        XCTAssertNil(mapperA.existingId(forIdentity: tokenA))

        // Controller instances each own distinct mappers (not a shared singleton)
        let ctrl1 = ViewerSessionWindowController(options: ViewerCliOptions(language: .en, isAppWindow: true))
        let ctrl2 = ViewerSessionWindowController(options: ViewerCliOptions(language: .en, isAppWindow: true))
        defer {
            ctrl1.cleanup()
            ctrl2.cleanup()
        }
        XCTAssertFalse(ctrl1.touchIdentityMapper === ctrl2.touchIdentityMapper)
    }

    // MARK: - Centralized GestureEventTapCoordinator (1 tap for 15 windows, routes exclusively to keyWindow)

    @MainActor
    func testCentralizedGestureEventTapCoordinatorUsesSingleTapAcross15WindowsAndRoutesToKeyWindowOnly() {
        var installCount = 0
        var removeCount = 0
        var activeKeyWindowId: ObjectIdentifier?

        let coordinator = GestureEventTapCoordinator(
            accessibilityChecker: { true },
            inputMonitoringChecker: { true },
            tapInstaller: {
                installCount += 1
                return .hidTap
            },
            tapRemover: {
                removeCount += 1
            },
            keyWindowIdProvider: { activeKeyWindowId }
        )

        var handledByWindow: [Int: Int] = [:]
        var windowTokens: [NSObject] = []

        // Register 15 concurrent remote windows
        for i in 0..<15 {
            let token = NSObject()
            windowTokens.append(token)
            let tokenId = ObjectIdentifier(token)
            coordinator.register(
                windowId: tokenId,
                wantsCapture: true,
                handler: { _, _ in
                    handledByWindow[i, default: 0] += 1
                    return true
                },
                onStateChange: { _ in }
            )
        }

        // Exactly ONE event tap installed across all 15 windows!
        XCTAssertEqual(installCount, 1)
        XCTAssertEqual(coordinator.registeredConsumerCount, 15)
        XCTAssertEqual(coordinator.activeInterceptionState, .hidTap)

        // Dispatch event when Window #7 is keyWindow -> ONLY Window #7 receives it
        activeKeyWindowId = ObjectIdentifier(windowTokens[7])
        let syntheticEvent = CGEvent(source: nil)!
        let consumed = coordinator.dispatchTappedEvent(type: .null, event: syntheticEvent)
        XCTAssertTrue(consumed)
        XCTAssertEqual(handledByWindow[7], 1)
        XCTAssertEqual(handledByWindow.values.reduce(0, +), 1)

        // Dispatch event when NO registered window is keyWindow -> passes through untouched
        activeKeyWindowId = ObjectIdentifier(NSObject())
        let notConsumed = coordinator.dispatchTappedEvent(type: .null, event: syntheticEvent)
        XCTAssertFalse(notConsumed)
        XCTAssertEqual(handledByWindow.values.reduce(0, +), 1)

        // Unregister 14 windows -> single tap stays alive for the 15th window
        for i in 0..<14 {
            coordinator.unregister(windowId: ObjectIdentifier(windowTokens[i]))
        }
        XCTAssertEqual(removeCount, 0)
        XCTAssertEqual(installCount, 1)

        // Unregister final window -> single tap is cleanly removed
        coordinator.unregister(windowId: ObjectIdentifier(windowTokens[14]))
        XCTAssertEqual(removeCount, 1)
        XCTAssertEqual(coordinator.registeredConsumerCount, 0)
    }

    @MainActor
    func testAppResizeCoalescesContentChangesAndRequiresHostSupport() async throws {
        _ = NSApplication.shared
        let pipe = Pipe()
        let fd = pipe.fileHandleForReading.fileDescriptor
        XCTAssertEqual(fcntl(fd, F_SETFL, O_NONBLOCK), 0)
        let controller = ViewerSessionWindowController(
            options: ViewerCliOptions(enableInput: true, isAppWindow: true),
            inputWriteHandle: pipe.fileHandleForWriting
        )
        defer { controller.cleanup() }
        var buffer = [UInt8](repeating: 0, count: 4096)
        let window = controller.prepareWindow()
        let wide = NSSize(width: 984, height: 480)
        controller.fitWindowToStreamResolution(width: 1280, height: 800)
        XCTAssertGreaterThan(window.contentAspectRatio.width, 0)
        window.setContentSize(NSSize(width: 800, height: 500))
        try await Task.sleep(nanoseconds: 220_000_000)
        XCTAssertLessThan(Darwin.read(fd, &buffer, buffer.count), 0)
        controller.applyNegotiatedFeatures(inputEnabled: true, touchpadPassthrough: false,
                                           showLocalCursor: true, appResizeEnabled: true)
        XCTAssertEqual(window.contentAspectRatio, .zero)
        window.setContentSize(NSSize(width: 750, height: 480))
        window.setContentSize(wide)
        try await Task.sleep(nanoseconds: 250_000_000)
        let count = Darwin.read(fd, &buffer, buffer.count)
        guard count > 0 else { return XCTFail("No resize request on viewer pipe") }
        var decoder = InputPipeDecoder()
        let messages = try decoder.append(Data(buffer.prefix(count)))
        XCTAssertEqual(messages.count, 1)
        guard case .appResize(984, 480, _) = messages.first else {
            return XCTFail("Expected the final logical content size")
        }
        controller.fitWindowToStreamResolution(width: 984, height: 480)
        XCTAssertEqual(window.contentView?.bounds.size, wide)
        controller.windowDidResize(Notification(name: NSWindow.didResizeNotification, object: window))
        try await Task.sleep(nanoseconds: 220_000_000)
        XCTAssertLessThan(Darwin.read(fd, &buffer, buffer.count), 0)
    }

    @MainActor
    func testAppWindowFitsKioskAndUltrawideStreamsWithoutCropping() {
        let available = NSSize(width: 1280, height: 720)
        XCTAssertEqual(
            ViewerSessionWindowController.fittedAppContentSize(
                video: NSSize(width: 1280, height: 800), available: available
            ), NSSize(width: 1152, height: 720)
        )
        XCTAssertEqual(
            ViewerSessionWindowController.fittedAppContentSize(
                video: NSSize(width: 3840, height: 1080), available: available
            ), NSSize(width: 1280, height: 360)
        )
    }

    @MainActor
    func testAppWindowDisablesFitWindowToStreamAutoCentering() {
        XCTAssertTrue(
            ViewerSessionWindowController.shouldAutoCenterAndFitWindow(isAppWindow: false, isFullScreen: false)
        )
        XCTAssertFalse(
            ViewerSessionWindowController.shouldAutoCenterAndFitWindow(isAppWindow: true, isFullScreen: false)
        )
        XCTAssertFalse(
            ViewerSessionWindowController.shouldAutoCenterAndFitWindow(isAppWindow: false, isFullScreen: true)
        )
    }

    // MARK: - Corner Dwell Disabled During Game Mode + Viewer CLI & Localization

    @MainActor
    func testCornerDwellAutomaticallyDisablesWhileGameModeIsActive() {
        let state = ViewerState(
            options: ViewerCliOptions(
                language: .en,
                enableInput: true,
                isAppWindow: true,
                deviceBadge: "Work Linux",
                enableCornerDwell: true,
                gameModeEnabled: false
            )
        )
        XCTAssertTrue(state.isCornerDwellEffective)

        state.gameModeEnabled = true
        XCTAssertFalse(state.isCornerDwellEffective)

        state.gameModeEnabled = false
        XCTAssertTrue(state.isCornerDwellEffective)
    }

    func testViewerCliOptionsParsesSeamlessAppFlags() throws {
        let parsed = try ViewerCliOptions.parse([
            "--lang", "pl",
            "--app-window",
            "--resize-app",
            "--device-badge", "Studio Linux",
            "--corner-dwell",
            "--game-mode",
            "--enable-input",
        ])
        XCTAssertEqual(parsed.language, .pl)
        XCTAssertTrue(parsed.isAppWindow)
        XCTAssertTrue(parsed.appResizeEnabled)
        XCTAssertEqual(parsed.deviceBadge, "Studio Linux")
        XCTAssertTrue(parsed.enableCornerDwell)
        XCTAssertTrue(parsed.gameModeEnabled)
        XCTAssertTrue(parsed.enableInput)
    }

    func testViewerReconnectAndGameModeLocalizationEnAndPlDistinct() {
        let en = LocalizedStrings.forLanguage(.en)
        let pl = LocalizedStrings.forLanguage(.pl)

        let pairs: [(String, String, String)] = [
            ("reconnectingTitle", en.reconnectingTitle, pl.reconnectingTitle),
            ("reconnectingSubtitle", en.reconnectingSubtitle, pl.reconnectingSubtitle),
            ("cancelReconnect", en.cancelReconnect, pl.cancelReconnect),
            ("hostLockedTitle", en.hostLockedTitle, pl.hostLockedTitle),
            ("hostLockedSubtitle", en.hostLockedSubtitle, pl.hostLockedSubtitle),
            ("accessRevokedTitle", en.accessRevokedTitle, pl.accessRevokedTitle),
            ("accessRevokedSubtitle", en.accessRevokedSubtitle, pl.accessRevokedSubtitle),
            ("processExitedTitle", en.processExitedTitle, pl.processExitedTitle),
            ("processExitedSubtitle", en.processExitedSubtitle, pl.processExitedSubtitle),
            ("gameModeLabel", en.gameModeLabel, pl.gameModeLabel),
            ("gameModeEscapeHint", en.gameModeEscapeHint, pl.gameModeEscapeHint),
            ("cornerDwellLabel", en.cornerDwellLabel, pl.cornerDwellLabel),
            ("closeRemoteWindow", en.closeRemoteWindow, pl.closeRemoteWindow),
        ]

        for (key, enVal, plVal) in pairs {
            XCTAssertFalse(enVal.isEmpty, "Viewer EN string \(key) must be non-empty")
            XCTAssertFalse(plVal.isEmpty, "Viewer PL string \(key) must be non-empty")
            XCTAssertNotEqual(enVal, plVal, "Viewer EN and PL strings for \(key) must be distinct")
        }
    }
}
