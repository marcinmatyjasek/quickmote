import AppKit
import ApplicationServices
import Combine
import CoreGraphics
import Dispatch
import Foundation
import QuickmoteViewerCore
import SwiftUI

/// Reusable native macOS viewer window controller that owns the `NSWindow`, `CALayer` video
/// surface, keyboard/scroll/gesture monitors, and `CGEventTap` gesture interceptor.
///
/// Used both **in-process inside `Quickmote.app`** (so `CGEventTap` runs directly under the main
/// LaunchServices `io.quickmote.app` process and its Accessibility / Input Monitoring TCC grants)
/// and by the standalone `QuickmoteViewer` CLI binary (`ViewerAppDelegate`).
@MainActor
public final class ViewerSessionWindowController: NSObject, NSWindowDelegate {
    // IOKit device-dependent modifier masks (IOLLEvent.h).
    private static let leftControlMask: UInt = 0x0000_0001
    private static let leftShiftMask: UInt = 0x0000_0002
    private static let rightShiftMask: UInt = 0x0000_0004
    private static let leftCommandMask: UInt = 0x0000_0008
    private static let rightCommandMask: UInt = 0x0000_0010
    private static let leftOptionMask: UInt = 0x0000_0020
    private static let rightOptionMask: UInt = 0x0000_0040 // NX_DEVICERALTKEYMASK (AltGr)
    private static let rightControlMask: UInt = 0x0000_2000

    private static let touchpadScrollSuppressionTailNs: UInt64 = 220_000_000

    public func onNextFrame(_ callback: @escaping () -> Void) {
        state.onNextFrame = callback
    }

    public static let remoteWindowIdentifierPrefix = "quickmote.remote."

    let state: ViewerState
    var touchIdentityMapper: TrackpadTouchIdentityMapper {
        state.touchIdentityMapper
    }
    private var window: NSWindow?
    private var registeredWindowId: ObjectIdentifier?
    private var keyMonitor: Any?
    private var titleCancellable: AnyCancellable?
    private var resolutionCancellable: AnyCancellable?
    private var lastAutoSizedResolution: (width: UInt32, height: UInt32)?
    private var appResizeEnabled: Bool
    private var pendingResize: Task<Void, Never>?
    private var lastRequestedSize: NSSize?
    private var fittingFirstFrame = false
    private var pressedModifierKeyCodes: Set<UInt16> = []
    private var swallowedShortcutKeyCodes: Set<UInt16> = []
    private var gestureTranslator = TrackpadGestureTranslator()
    private var touchpadTracker = TouchpadContactTracker()
    private var swipeRecognizer = TrackpadSwipeRecognizer()
    private var lastRawSwipeNs: UInt64 = 0
    private var lastMultitouchActiveNs: UInt64 = 0
    private var didCleanup = false

    /// Invoked once when the viewer window closes.
    public var onWindowClosed: (() -> Void)?
    public var onGesturePermissionChanged: (() -> Void)?

    public var captureGestures = true {
        didSet { refreshGestureCapture() }
    }

    public var missingGesturePermission: GesturePermission? {
        state.gestureInterception.missingPermission
    }

    public init(
        options: ViewerCliOptions,
        videoReadHandle: FileHandle? = nil,
        inputWriteHandle: FileHandle? = nil
    ) {
        appResizeEnabled = options.isAppWindow && options.enableInput && options.appResizeEnabled
        self.state = ViewerState(
            options: options,
            videoReadHandle: videoReadHandle,
            inputWriteHandle: inputWriteHandle
        )
        super.init()
    }

    public var isInputEnabled: Bool {
        state.inputEnabled
    }

    public var isInputCaptureActive: Bool {
        state.inputCaptureActive
    }

    public var isKeyRemoteWindow: Bool {
        window?.isKeyWindow == true
    }

    public func ownsWindow(_ candidate: NSWindow?) -> Bool {
        guard let candidate, let window else { return false }
        return candidate === window
    }

    public func beginReconnecting(reason: String) {
        state.beginReconnecting(reason: reason)
    }

    public func markHostLocked() {
        state.markHostLocked()
    }

    public func markRevoked() {
        state.markRevoked()
    }

    public func markProcessExited() {
        state.markProcessExited()
    }

    public func setExpectedWindowIdentity(_ identity: String?) {
        state.setExpectedWindowIdentity(identity)
    }

    public func toggleHud() {
        state.toggleHud()
    }

    public func toggleLanguage() {
        state.toggleLanguage()
    }

    public func toggleInputCapture() {
        state.toggleInputCapture()
    }

    public var isAudioMuted: Bool {
        state.audioMuted
    }

    public func toggleAudioMute() {
        state.toggleAudioMute()
    }

    public func setAudioMuted(_ muted: Bool) {
        state.setAudioMuted(muted)
    }

    /// Updates runtime input/touchpad/cursor flags after QUIC feature negotiation completes.
    public func applyNegotiatedFeatures(
        inputEnabled: Bool,
        touchpadPassthrough: Bool,
        showLocalCursor: Bool,
        appResizeEnabled: Bool = false
    ) {
        if !inputEnabled || state.touchpadPassthroughEnabled != touchpadPassthrough {
            cancelActiveTouchpad()
        }
        state.inputEnabled = inputEnabled
        if !inputEnabled {
            state.inputCaptureActive = false
        }
        state.touchpadPassthroughEnabled = touchpadPassthrough
        state.showLocalCursor = showLocalCursor
        self.appResizeEnabled = state.isAppWindow && inputEnabled && appResizeEnabled
        if self.appResizeEnabled {
            // Negotiation can arrive after the first frame set a fixed aspect ratio.
            window?.contentResizeIncrements = NSSize(width: 1, height: 1)
            if let current = state.currentResolution,
               let actual = window?.contentView?.bounds.size,
               actual.width.rounded() != CGFloat(current.width)
                || actual.height.rounded() != CGFloat(current.height)
            {
                scheduleAppResize(content: actual)
            }
        } else {
            pendingResize?.cancel()
            pendingResize = nil
            lastRequestedSize = nil
        }
        refreshGestureCapture()
    }

    static func makeWindow(state: ViewerState) -> NSWindow {
        let contentView = ViewerWindowView(state: state)
        let hostingView = NSHostingView(rootView: contentView)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = state.effectiveWindowTitle
        window.minSize = state.isAppWindow
            ? NSSize(width: 360, height: 180)
            : NSSize(width: 640, height: 360)
        window.backgroundColor = .black
        window.acceptsMouseMovedEvents = true
        window.contentView = hostingView
        window.isReleasedWhenClosed = false
        window.identifier = NSUserInterfaceItemIdentifier(
            state.isAppWindow
                ? "\(remoteWindowIdentifierPrefix)app"
                : "\(remoteWindowIdentifierPrefix)desktop"
        )
        window.addTitlebarAccessoryViewController(SessionTitlebar.accessory(for: state))
        return window
    }

    func prepareWindow() -> NSWindow {
        let window = Self.makeWindow(state: state)
        self.window = window
        window.delegate = self
        return window
    }

    /// Creates and presents the viewer window, installs input/gesture taps, and starts reading video frames.
    public func show() {
        if let existing = window {
            existing.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }

        let window = prepareWindow()
        window.center()
        window.makeKeyAndOrderFront(nil)

        state.onRequestClose = { [weak window] in
            window?.close()
        }
        state.onToggleFullscreen = { [weak window] in
            window?.toggleFullScreen(nil)
        }
        state.onTrackpadTouches = { [weak self] touches in
            self?.handleTrackpadTouches(touches)
        }
        state.onInputCaptureChanged = { [weak self] in
            self?.refreshGestureCapture()
        }
        state.onRetryGestureCapture = { [weak self] in
            self?.refreshGestureCapture()
        }

        if state.customTitle?.isEmpty != false {
            titleCancellable = state.$language.sink { [weak window] language in
                window?.title = LocalizedStrings.forLanguage(language).windowTitle
            }
        }
        resolutionCancellable = state.$currentResolution.sink { [weak self] resolution in
            guard let self, let resolution else { return }
            self.fitWindowToStreamResolution(width: resolution.width, height: resolution.height)
        }

        installKeyboardMonitor()
        refreshGestureCapture()
        NSApp.activate(ignoringOtherApps: true)
        state.startPipeReader()
    }

    /// Programmatically closes the viewer window and tears down monitors, event tap, and pipes.
    public func close() {
        if let window {
            window.close()
        } else {
            cleanup()
        }
    }

    public func cleanup() {
        guard !didCleanup else { return }
        didCleanup = true
        pendingResize?.cancel()
        releaseTrackedKeys()
        if let registeredWindowId {
            GestureEventTapCoordinator.shared.unregister(windowId: registeredWindowId)
            self.registeredWindowId = nil
        }
        state.stopPipeReader()
        if let keyMonitor {
            NSEvent.removeMonitor(keyMonitor)
            self.keyMonitor = nil
        }
        titleCancellable?.cancel()
        resolutionCancellable?.cancel()
        window?.delegate = nil
        window = nil
    }

    public func windowDidBecomeKey(_ notification: Notification) {
        refreshGestureCapture()
    }

    public func windowDidResignKey(_ notification: Notification) {
        releaseTrackedKeys()
    }

    public func windowDidResize(_ notification: Notification) {
        guard !fittingFirstFrame, let window, window === (notification.object as? NSWindow),
              let size = window.contentView?.bounds.size else { return }
        scheduleAppResize(content: size)
    }

    private func scheduleAppResize(content: NSSize) {
        guard appResizeEnabled, !didCleanup, content.width > 0, content.height > 0 else { return }
        // AppKit points correspond to the Linux app's logical pixels. Multiplying
        // by the Retina scale would halve text size on a high-density Mac display.
        let size = NSSize(width: content.width.rounded(), height: content.height.rounded())
        pendingResize?.cancel()
        pendingResize = nil
        guard lastRequestedSize != size else { return }
        pendingResize = Task { [weak self] in
            // Commit the final drag position, including zoom, tiling and full screen.
            try? await Task.sleep(nanoseconds: 160_000_000)
            guard !Task.isCancelled, let self else { return }
            self.pendingResize = nil
            guard !self.state.reconnectState.blocksInput else { return }
            self.lastRequestedSize = size
            self.state.emitAppResize(width: UInt16(clamping: Int(size.width)),
                                     height: UInt16(clamping: Int(size.height)))
        }
    }

    public func windowWillClose(_ notification: Notification) {
        if !didCleanup && state.isAppWindow && state.streamPhase != .ended {
            state.emitAppClose()
        }
        cleanup()
        let callback = onWindowClosed
        onWindowClosed = nil
        callback?()
    }

    /// Returns `false` for Seamless Apps windows and Full Screen windows so user window placement
    /// and resizing never jumps back to screen center on resolution updates.
    public static func shouldAutoCenterAndFitWindow(isAppWindow: Bool, isFullScreen: Bool) -> Bool {
        !isAppWindow && !isFullScreen
    }

    static func fittedAppContentSize(video: NSSize, available: NSSize) -> NSSize {
        let factor = min(available.width / video.width, available.height / video.height)
        return NSSize(width: max(1, (video.width * factor).rounded()),
                      height: max(1, (video.height * factor).rounded()))
    }

    /// App streams fit once at the user's current position. Desktop streams keep their
    /// native pixel sizing and centering behavior on each resolution change.
    func fitWindowToStreamResolution(width: UInt32, height: UInt32) {
        guard width > 0, height > 0, let window else { return }
        if state.isAppWindow {
            guard !window.styleMask.contains(.fullScreen), !window.inLiveResize else { return }
            let video = NSSize(width: CGFloat(width), height: CGFloat(height))
            if !appResizeEnabled { window.contentAspectRatio = video }
            guard lastAutoSizedResolution == nil, pendingResize == nil, lastRequestedSize == nil else { return }
            lastAutoSizedResolution = (width, height)
            let old = window.frame
            let visible = (window.screen ?? NSScreen.main)?.visibleFrame ?? old
            let content = appResizeEnabled ? video : window.contentRect(forFrameRect: old).size
            let available = window.contentRect(forFrameRect: visible)
            let size = Self.fittedAppContentSize(
                video: video,
                available: NSSize(width: min(content.width, available.width),
                                  height: min(content.height, available.height))
            )
            var frame = window.frameRect(forContentRect: NSRect(origin: .zero, size: size))
            frame.origin = NSPoint(x: min(max(old.minX, visible.minX), visible.maxX - frame.width),
                                   y: max(visible.minY, min(old.maxY, visible.maxY) - frame.height))
            fittingFirstFrame = true
            window.setFrame(frame, display: true)
            fittingFirstFrame = false
            if appResizeEnabled, let actual = window.contentView?.bounds.size, actual != video {
                scheduleAppResize(content: actual)
            }
            return
        }
        guard Self.shouldAutoCenterAndFitWindow(
            isAppWindow: state.isAppWindow,
            isFullScreen: window.styleMask.contains(.fullScreen)
        ) else {
            return
        }
        if let prev = lastAutoSizedResolution, prev.width == width, prev.height == height {
            return
        }
        lastAutoSizedResolution = (width, height)

        let visible = (window.screen ?? NSScreen.main)?.visibleFrame
            ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let scale = max(1.0, window.backingScaleFactor)

        let idealContentWidth = CGFloat(width) / scale
        let idealContentHeight = CGFloat(height) / scale

        // Account for the title bar chrome when computing maximum content dimensions.
        let frameDelta = window.frameRect(forContentRect: NSRect(x: 0, y: 0, width: 800, height: 600))
        let chromeWidth = max(0, frameDelta.width - 800)
        let chromeHeight = max(0, frameDelta.height - 600)
        let maxContentWidth = max(640, visible.width - chromeWidth)
        let maxContentHeight = max(360, visible.height - chromeHeight)

        let fitScale = min(
            1.0,
            maxContentWidth / max(1.0, idealContentWidth),
            maxContentHeight / max(1.0, idealContentHeight)
        )
        let targetContentSize = NSSize(
            width: max(640, floor(idealContentWidth * fitScale)),
            height: max(360, floor(idealContentHeight * fitScale))
        )
        let targetFrame = window.frameRect(
            forContentRect: NSRect(origin: .zero, size: targetContentSize)
        )
        let centeredOrigin = NSPoint(
            x: floor(visible.minX + (visible.width - targetFrame.width) / 2.0),
            y: floor(visible.minY + (visible.height - targetFrame.height) / 2.0)
        )
        window.setFrame(NSRect(origin: centeredOrigin, size: targetFrame.size), display: true)
    }

    private func releaseTrackedKeys() {
        pressedModifierKeyCodes.removeAll()
        swallowedShortcutKeyCodes.removeAll()
        _ = gestureTranslator.cancelActiveGestures()
        cancelActiveTouchpad()
        state.emitReleaseAll()
    }

    private func cancelActiveTouchpad() {
        swipeRecognizer = TrackpadSwipeRecognizer()
        lastRawSwipeNs = 0
        touchIdentityMapper.reset()
        if let lift = touchpadTracker.cancel() {
            lastMultitouchActiveNs = DispatchTime.now().uptimeNanoseconds
            state.emitTouchpadFrame(contacts: lift)
        }
    }

    func handleTrackpadTouches(_ touches: [RawTrackpadTouch]) {
        guard captureGestures, state.inputEnabled, state.inputCaptureActive else { return }
        guard state.touchpadPassthroughEnabled else {
            if let swipe = swipeRecognizer.update(touches) {
                lastRawSwipeNs = DispatchTime.now().uptimeNanoseconds
                emitGestureActions(gestureTranslator.handleSwipe(
                    deltaX: swipe.dx, deltaY: swipe.dy,
                    optionHeld: NSEvent.modifierFlags.contains(.option)
                ))
            }
            return
        }
        let wasActive = touchpadTracker.isMultitouchActive
        if let contacts = touchpadTracker.update(touching: touches) {
            if touchpadTracker.isMultitouchActive || wasActive {
                lastMultitouchActiveNs = DispatchTime.now().uptimeNanoseconds
            }
            state.emitTouchpadFrame(contacts: contacts)
        }
    }

    /// Reconciles registration with the centralized `GestureEventTapCoordinator` without creating
    /// per-window `CGEventTap` instances or triggering repeated OS permission prompts.
    public func refreshGestureCapture() {
        let previous = state.gestureInterception
        let wantsCapture = captureGestures && !didCleanup && window != nil && state.inputEnabled && state.inputCaptureActive

        if let targetWindow = window {
            let windowId = ObjectIdentifier(targetWindow)
            registeredWindowId = windowId
            GestureEventTapCoordinator.shared.register(
                windowId: windowId,
                wantsCapture: wantsCapture,
                handler: { [weak self] type, event in
                    self?.handleTouchpadEventTap(type: type, event: event) ?? false
                },
                onStateChange: { [weak self] reported in
                    guard let self else { return }
                    let effective: GestureInterceptionState = self.captureGestures ? reported : .disabled
                    if self.state.gestureInterception != effective {
                        if self.state.gestureInterception.isBlockingMacOsGestures && !effective.isBlockingMacOsGestures {
                            self.cancelActiveTouchpad()
                        }
                        self.state.gestureInterception = effective
                        self.onGesturePermissionChanged?()
                    }
                }
            )
            if !wantsCapture {
                cancelActiveTouchpad()
                let next: GestureInterceptionState = captureGestures ? .unavailable : .disabled
                if state.gestureInterception != next {
                    state.gestureInterception = next
                    onGesturePermissionChanged?()
                }
            }
        } else {
            if let registeredWindowId {
                GestureEventTapCoordinator.shared.unregister(windowId: registeredWindowId)
                self.registeredWindowId = nil
            }
            cancelActiveTouchpad()
            let next: GestureInterceptionState = captureGestures ? .unavailable : .disabled
            if previous != next {
                state.gestureInterception = next
                onGesturePermissionChanged?()
            }
        }
    }

    private func handleTouchpadEventTap(type: CGEventType, event: CGEvent) -> Bool {
        guard let targetWindow = window else {
            return false
        }

        let isFullscreen = targetWindow.styleMask.contains(.fullScreen)
        let pointerInsideWindow = targetWindow.frame.contains(NSEvent.mouseLocation)

        var hasNSEvent = false
        var subtypeRaw: Int16 = 0
        var indirectTouches: [NSTouch] = []
        var touchingIndirect: [NSTouch] = []

        if type.rawValue == TouchpadEventTapPolicy.gestureEventTypeRaw {
            if let nsEvent = NSEvent(cgEvent: event) {
                hasNSEvent = true
                subtypeRaw = nsEvent.subtype.rawValue
                if subtypeRaw == 0 {
                    indirectTouches = nsEvent.allTouches().filter { $0.type == .indirect }
                    touchingIndirect = indirectTouches.filter { !$0.phase.intersection(.touching).isEmpty }
                }
            }
        }

        let decision = TouchpadEventTapPolicy.decide(
            TouchpadTapEventInput(
                eventTypeRaw: type.rawValue,
                hasNSEvent: hasNSEvent,
                subtypeRaw: subtypeRaw,
                indirectTouchCount: indirectTouches.count,
                touchingCount: touchingIndirect.count,
                isMultitouchActive: touchpadTracker.isMultitouchActive || swipeRecognizer.isTracking,
                windowIsKey: targetWindow.isKeyWindow,
                inputEnabled: state.inputEnabled,
                inputCaptureActive: state.inputCaptureActive,
                touchpadPassthroughEnabled: state.touchpadPassthroughEnabled,
                isFullscreen: isFullscreen,
                pointerInsideWindow: pointerInsideWindow
            )
        )

        switch decision {
        case .passThrough:
            return false
        case .consumeOnly:
            return true
        case .forwardTouchesAndConsume:
            let samples = touchIdentityMapper.mapIndirectTouches(touchingIndirect)
            handleTrackpadTouches(samples)
            return true
        }
    }

    private func isEventTargetedAtThisViewerWindow(_ event: NSEvent) -> Bool {
        guard let targetWindow = window, targetWindow.isKeyWindow else {
            return false
        }
        if let eventWindow = event.window, eventWindow !== targetWindow {
            return false
        }
        return true
    }

    private func installKeyboardMonitor() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(
            matching: [.keyDown, .keyUp, .flagsChanged, .scrollWheel, .magnify, .smartMagnify, .swipe]
        ) { [weak self] event in
            guard let self else { return event }
            switch event.type {
            case .scrollWheel:
                return self.handleScrollEvent(event)
            case .magnify, .smartMagnify, .swipe:
                return self.handleTrackpadGestureEvent(event)
            default:
                return self.handleKeyboardEvent(event)
            }
        }
    }

    private func handleTrackpadGestureEvent(_ event: NSEvent) -> NSEvent? {
        guard captureGestures, state.inputEnabled, state.inputCaptureActive else {
            return event
        }
        guard isEventTargetedAtThisViewerWindow(event) else {
            return event
        }

        if state.touchpadPassthroughEnabled {
            switch event.type {
            case .magnify, .swipe:
                return nil
            case .smartMagnify:
                emitGestureActions(gestureTranslator.handleSmartMagnify())
                return nil
            default:
                return event
            }
        }

        let actions: [TrackpadGestureAction]
        switch event.type {
        case .magnify:
            let phase = Self.mapGesturePhase(event.phase)
            actions = gestureTranslator.handleMagnify(
                magnification: Double(event.magnification),
                phase: phase
            )
        case .smartMagnify:
            actions = gestureTranslator.handleSmartMagnify()
        case .swipe:
            // A high-level event may trail the same raw swipe, including just after lift.
            if swipeRecognizer.isTracking || (lastRawSwipeNs != 0 &&
                DispatchTime.now().uptimeNanoseconds &- lastRawSwipeNs <= Self.touchpadScrollSuppressionTailNs) {
                return nil
            }
            let optionHeld = event.modifierFlags.contains(.option)
            actions = gestureTranslator.handleSwipe(
                deltaX: Double(event.deltaX),
                deltaY: Double(event.deltaY),
                optionHeld: optionHeld
            )
        default:
            return event
        }

        emitGestureActions(actions)
        return nil
    }

    private func emitGestureActions(_ actions: [TrackpadGestureAction]) {
        for action in actions {
            switch action {
            case .key(let macKeycode, let keyState, let modifiers):
                state.emitKeyEvent(
                    macKeycode: macKeycode,
                    state: keyState,
                    modifiers: modifiers,
                    characters: nil
                )
            case .scroll(let dx120, let dy120):
                state.emitMouseScroll(dx120: dx120, dy120: dy120)
            }
        }
    }

    private static func mapGesturePhase(_ phase: NSEvent.Phase) -> TrackpadGesturePhase {
        if phase.contains(.began) {
            return .began
        }
        if phase.contains(.ended) {
            return .ended
        }
        if phase.contains(.cancelled) {
            return .cancelled
        }
        if phase.contains(.changed) || phase.contains(.stationary) {
            return .changed
        }
        return .discrete
    }

    private func handleScrollEvent(_ event: NSEvent) -> NSEvent? {
        guard state.inputEnabled, state.inputCaptureActive else {
            return event
        }
        guard isEventTargetedAtThisViewerWindow(event) else {
            return event
        }
        if captureGestures && state.touchpadPassthroughEnabled && event.hasPreciseScrollingDeltas {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            let withinTail = lastMultitouchActiveNs != 0
                && (nowNs &- lastMultitouchActiveNs) <= Self.touchpadScrollSuppressionTailNs
            if touchpadTracker.isMultitouchActive || withinTail || !event.momentumPhase.isEmpty {
                return nil
            }
        }
        let (dx120, dy120) = VideoCoordinateMapper.scaleScrollDeltaTo120(
            deltaX: event.scrollingDeltaX,
            deltaY: event.scrollingDeltaY,
            hasPreciseDeltas: event.hasPreciseScrollingDeltas
        )
        if dx120 != 0 || dy120 != 0 {
            state.emitMouseScroll(dx120: dx120, dy120: dy120)
        }
        return nil
    }

    private func handleKeyboardEvent(_ event: NSEvent) -> NSEvent? {
        guard isEventTargetedAtThisViewerWindow(event) else {
            return event
        }
        if state.reconnectState.blocksInput {
            // Allow local keyboard focus (e.g. Return/Escape on Cancel button) while disconnected.
            return event
        }
        let modifiers = Self.extractModifiers(from: event.modifierFlags)
        let captureActive = state.inputEnabled && state.inputCaptureActive

        switch event.type {
        case .keyDown:
            let keyString = Self.shortcutKeyString(for: event)
            if let action = state.localShortcuts.match(
                key: keyString,
                modifiers: modifiers,
                inputCaptureActive: captureActive
            ) {
                swallowedShortcutKeyCodes.insert(event.keyCode)
                if !event.isARepeat {
                    performLocalShortcut(action)
                }
                return nil
            }

            guard captureActive else {
                return event
            }

            let keyState: InputKeyState = event.isARepeat ? .repeat : .pressed
            let characters = (event.characters?.isEmpty == false) ? event.characters : nil
            state.emitKeyEvent(
                macKeycode: event.keyCode,
                state: keyState,
                modifiers: modifiers,
                characters: characters
            )
            return nil

        case .keyUp:
            if swallowedShortcutKeyCodes.remove(event.keyCode) != nil {
                return nil
            }

            guard captureActive else {
                return event
            }

            let characters = (event.characters?.isEmpty == false) ? event.characters : nil
            state.emitKeyEvent(
                macKeycode: event.keyCode,
                state: .released,
                modifiers: modifiers,
                characters: characters
            )
            return nil

        case .flagsChanged:
            guard captureActive else {
                return event
            }

            // macOS reports Caps Lock as a latched state bit, whereas Linux evdev toggles on each
            // key press; emit a quick press+release pulse whenever the latched state changes.
            if event.keyCode == 57 {
                let capsActive = event.modifierFlags.contains(.capsLock)
                let wasActive = pressedModifierKeyCodes.contains(57)
                guard capsActive != wasActive else {
                    return nil
                }
                if capsActive {
                    pressedModifierKeyCodes.insert(57)
                } else {
                    pressedModifierKeyCodes.remove(57)
                }
                state.emitKeyEvent(
                    macKeycode: 57,
                    state: .pressed,
                    modifiers: modifiers,
                    characters: nil
                )
                state.emitKeyEvent(
                    macKeycode: 57,
                    state: .released,
                    modifiers: modifiers,
                    characters: nil
                )
                return nil
            }

            guard let isPressed = Self.modifierKeyIsPressed(
                keyCode: event.keyCode,
                flags: event.modifierFlags,
                currentlyPressed: pressedModifierKeyCodes.contains(event.keyCode)
            ) else {
                return nil
            }

            if isPressed {
                pressedModifierKeyCodes.insert(event.keyCode)
            } else {
                pressedModifierKeyCodes.remove(event.keyCode)
            }

            state.emitKeyEvent(
                macKeycode: event.keyCode,
                state: isPressed ? .pressed : .released,
                modifiers: modifiers,
                characters: nil
            )
            return nil

        default:
            return event
        }
    }

    private func performLocalShortcut(_ action: LocalShortcutAction) {
        switch action {
        case .toggleDiagnostics:
            state.toggleHud()
        case .releaseKeyboardCapture:
            if state.inputEnabled {
                pressedModifierKeyCodes.removeAll()
                state.toggleInputCapture()
            }
        case .toggleFullscreen:
            state.requestToggleFullscreen()
        case .toggleLanguage:
            state.toggleLanguage()
        case .endSession:
            state.requestClose()
        }
    }

    private static func extractModifiers(from flags: NSEvent.ModifierFlags) -> InputModifiers {
        var result: InputModifiers = []
        if flags.contains(.shift) {
            result.insert(.shift)
        }
        if flags.contains(.control) {
            result.insert(.control)
        }
        if flags.contains(.option) {
            result.insert(.option)
        }
        if flags.contains(.command) {
            result.insert(.command)
        }
        // Track Right Option (NX_DEVICERALTKEYMASK = 0x40) explicitly for Polish AltGr diacritics.
        if (flags.rawValue & rightOptionMask) != 0 {
            result.insert(.rightOption)
            result.insert(.option)
        }
        return result
    }

    private static func shortcutKeyString(for event: NSEvent) -> String {
        if event.keyCode == 53 {
            return "escape"
        }
        return event.charactersIgnoringModifiers ?? ""
    }

    private static func modifierKeyIsPressed(
        keyCode: UInt16,
        flags: NSEvent.ModifierFlags,
        currentlyPressed: Bool
    ) -> Bool? {
        let raw = flags.rawValue
        let nextPressed: Bool

        switch keyCode {
        case 56: // Left Shift
            if (raw & (leftShiftMask | rightShiftMask)) != 0 {
                nextPressed = (raw & leftShiftMask) != 0
            } else {
                nextPressed = flags.contains(.shift)
            }
        case 60: // Right Shift
            if (raw & (leftShiftMask | rightShiftMask)) != 0 {
                nextPressed = (raw & rightShiftMask) != 0
            } else {
                nextPressed = flags.contains(.shift)
            }
        case 59: // Left Control
            if (raw & (leftControlMask | rightControlMask)) != 0 {
                nextPressed = (raw & leftControlMask) != 0
            } else {
                nextPressed = flags.contains(.control)
            }
        case 62: // Right Control
            if (raw & (leftControlMask | rightControlMask)) != 0 {
                nextPressed = (raw & rightControlMask) != 0
            } else {
                nextPressed = flags.contains(.control)
            }
        case 58: // Left Option
            if (raw & (leftOptionMask | rightOptionMask)) != 0 {
                nextPressed = (raw & leftOptionMask) != 0
            } else {
                nextPressed = flags.contains(.option)
            }
        case 61: // Right Option (AltGr)
            if (raw & (leftOptionMask | rightOptionMask)) != 0 {
                nextPressed = (raw & rightOptionMask) != 0
            } else {
                nextPressed = flags.contains(.option)
            }
        case 55: // Left Command
            if (raw & (leftCommandMask | rightCommandMask)) != 0 {
                nextPressed = (raw & leftCommandMask) != 0
            } else {
                nextPressed = flags.contains(.command)
            }
        case 54: // Right Command
            if (raw & (leftCommandMask | rightCommandMask)) != 0 {
                nextPressed = (raw & rightCommandMask) != 0
            } else {
                nextPressed = flags.contains(.command)
            }
        case 57: // Caps Lock
            nextPressed = flags.contains(.capsLock)
        default:
            return nil
        }

        if nextPressed == currentlyPressed {
            return nil
        }
        return nextPressed
    }
}
