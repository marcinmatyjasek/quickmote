import AppKit
import Combine
import CoreGraphics
import Dispatch
import Foundation
import QuickmoteViewerCore
import SwiftUI

/// AppKit lifecycle delegate creating the native macOS window, menu bar,
/// local shortcut & M3 keyboard/touchpad capture monitors, and stdin/stdout pipe lifecycle.
@MainActor
final class ViewerAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    // IOKit device-dependent modifier masks (IOLLEvent.h).
    private static let leftControlMask: UInt = 0x0000_0001
    private static let leftShiftMask: UInt = 0x0000_0002
    private static let rightShiftMask: UInt = 0x0000_0004
    private static let leftCommandMask: UInt = 0x0000_0008
    private static let rightCommandMask: UInt = 0x0000_0010
    private static let leftOptionMask: UInt = 0x0000_0020
    private static let rightOptionMask: UInt = 0x0000_0040 // NX_DEVICERALTKEYMASK (AltGr)
    private static let rightControlMask: UInt = 0x0000_2000

    private static let gestureEventTypeRaw: UInt32 = 29 // NSEvent.EventType.gesture (touches + Dock fluid swipes)
    private static let touchpadGestureEventMask: CGEventMask =
        (CGEventMask(1) << UInt64(NSEvent.EventType.gesture.rawValue))
        | (CGEventMask(1) << UInt64(NSEvent.EventType.magnify.rawValue))
        | (CGEventMask(1) << UInt64(NSEvent.EventType.swipe.rawValue))
        | (CGEventMask(1) << UInt64(NSEvent.EventType.rotate.rawValue))
        | (CGEventMask(1) << UInt64(NSEvent.EventType.beginGesture.rawValue))
        | (CGEventMask(1) << UInt64(NSEvent.EventType.endGesture.rawValue))
    private static let touchpadScrollSuppressionTailNs: UInt64 = 220_000_000

    private let state: ViewerState
    private var window: NSWindow?
    private var keyMonitor: Any?
    private var titleCancellable: AnyCancellable?
    private var resolutionCancellable: AnyCancellable?
    private var lastAutoSizedResolution: (width: UInt32, height: UInt32)?
    private var pressedModifierKeyCodes: Set<UInt16> = []
    private var swallowedShortcutKeyCodes: Set<UInt16> = []
    private var gestureTranslator = TrackpadGestureTranslator()
    private var touchpadTracker = TouchpadContactTracker()
    private var lastMultitouchActiveNs: UInt64 = 0
    private var touchpadEventTap: CFMachPort?
    private var touchpadEventTapSource: CFRunLoopSource?

    init(options: ViewerCliOptions) {
        self.state = ViewerState(options: options)
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        setupMenuBar()

        let contentView = ViewerWindowView(state: state)
        let hostingView = NSHostingView(rootView: contentView)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = state.effectiveWindowTitle
        window.minSize = NSSize(width: 640, height: 360)
        window.backgroundColor = .black
        window.acceptsMouseMovedEvents = true
        window.contentView = hostingView
        window.delegate = self
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window

        state.onRequestClose = { [weak window] in
            window?.close()
        }
        state.onToggleFullscreen = { [weak window] in
            window?.toggleFullScreen(nil)
        }
        state.onTrackpadTouches = { [weak self] touches in
            self?.handleTrackpadTouches(touches)
        }
        state.onInputCaptureDeactivated = { [weak self] in
            self?.cancelActiveTouchpad()
        }

        titleCancellable = state.$language.sink { [weak self] _ in
            guard let self else { return }
            self.window?.title = self.state.effectiveWindowTitle
        }
        resolutionCancellable = state.$currentResolution.sink { [weak self] resolution in
            guard let self, let resolution else { return }
            self.fitWindowToStreamResolution(width: resolution.width, height: resolution.height)
        }

        installKeyboardMonitor()
        if state.inputEnabled && state.touchpadPassthroughEnabled {
            installTouchpadEventTap()
        }
        NSApp.activate(ignoringOtherApps: true)
        state.startPipeReader()
    }

    func applicationWillTerminate(_ notification: Notification) {
        releaseTrackedKeys()
        removeTouchpadEventTap()
        state.stopPipeReader()
        if let keyMonitor {
            NSEvent.removeMonitor(keyMonitor)
            self.keyMonitor = nil
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func windowDidResignKey(_ notification: Notification) {
        releaseTrackedKeys()
    }

    func windowWillClose(_ notification: Notification) {
        releaseTrackedKeys()
        removeTouchpadEventTap()
        state.stopPipeReader()
    }

    @objc private func toggleDiagnosticsAction() {
        state.toggleHud()
    }

    @objc private func toggleLanguageAction() {
        state.toggleLanguage()
    }

    @objc private func toggleInputCaptureAction() {
        state.toggleInputCapture()
    }

    /// Resizes the viewer window cleanly to match the incoming video stream's aspect ratio and
    /// physical pixel dimensions (scaled for Retina `backingScaleFactor`, clamped to the active
    /// display's `visibleFrame`) whenever stream resolution changes.
    private func fitWindowToStreamResolution(width: UInt32, height: UInt32) {
        guard width > 0, height > 0, let window else { return }
        if let prev = lastAutoSizedResolution, prev.width == width, prev.height == height {
            return
        }
        lastAutoSizedResolution = (width, height)

        // Never override size when the user already switched to macOS Full Screen.
        if window.styleMask.contains(.fullScreen) {
            return
        }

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
        TrackpadTouchIdentityMapper.shared.reset()
        if let lift = touchpadTracker.cancel() {
            lastMultitouchActiveNs = DispatchTime.now().uptimeNanoseconds
            state.emitTouchpadFrame(contacts: lift)
        }
    }

    func handleTrackpadTouches(_ touches: [RawTrackpadTouch]) {
        guard state.inputEnabled, state.inputCaptureActive, state.touchpadPassthroughEnabled else {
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

    private func installTouchpadEventTap() {
        guard touchpadEventTap == nil else { return }

        let userInfo = Unmanaged.passUnretained(self).toOpaque()
        // Prefer .cghidEventTap so Quickmote intercepts Dock/Mission Control/Spaces gestures
        // BEFORE macOS WindowServer processes them; fall back to .cgSessionEventTap if unavailable.
        let createdTap =
            CGEvent.tapCreate(
                tap: .cghidEventTap,
                place: .headInsertEventTap,
                options: .defaultTap,
                eventsOfInterest: Self.touchpadGestureEventMask,
                callback: Self.touchpadEventTapCallback,
                userInfo: userInfo
            )
            ?? CGEvent.tapCreate(
                tap: .cgSessionEventTap,
                place: .headInsertEventTap,
                options: .defaultTap,
                eventsOfInterest: Self.touchpadGestureEventMask,
                callback: Self.touchpadEventTapCallback,
                userInfo: userInfo
            )

        guard let tap = createdTap else {
            let note = "touchpad: CGEventTap unavailable (grant Accessibility / Input Monitoring to block macOS 3/4-finger system gestures); 2-finger native touchpad passthrough remains active\n"
            FileHandle.standardError.write(Data(note.utf8))
            return
        }

        let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0)
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        touchpadEventTap = tap
        touchpadEventTapSource = source
    }

    private func removeTouchpadEventTap() {
        if let tap = touchpadEventTap {
            CGEvent.tapEnable(tap: tap, enable: false)
        }
        if let source = touchpadEventTapSource {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
            touchpadEventTapSource = nil
        }
        if let tap = touchpadEventTap {
            CFMachPortInvalidate(tap)
            touchpadEventTap = nil
        }
    }

    /// Synchronous main-run-loop bridge for `CGEventTapCallBack` arguments into `@MainActor`.
    private struct MainThreadEventTapContext: @unchecked Sendable {
        let userInfo: UnsafeMutableRawPointer
        let event: CGEvent
    }

    private nonisolated static let touchpadEventTapCallback: CGEventTapCallBack = { _, type, event, userInfo in
        guard let userInfo else {
            return Unmanaged.passUnretained(event)
        }
        let context = MainThreadEventTapContext(userInfo: userInfo, event: event)
        let shouldConsume = MainActor.assumeIsolated {
            let delegate = Unmanaged<ViewerAppDelegate>.fromOpaque(context.userInfo).takeUnretainedValue()
            return delegate.handleTouchpadEventTap(type: type, event: context.event)
        }
        return shouldConsume ? nil : Unmanaged.passUnretained(event)
    }

    private func handleTouchpadEventTap(type: CGEventType, event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let tap = touchpadEventTap {
                CGEvent.tapEnable(tap: tap, enable: true)
            }
            return false
        }

        guard let targetWindow = window,
              targetWindow.isKeyWindow,
              state.inputEnabled,
              state.inputCaptureActive,
              state.touchpadPassthroughEnabled
        else {
            return false
        }

        let isFullscreen = targetWindow.styleMask.contains(.fullScreen)
        let pointerInsideWindow = targetWindow.frame.contains(NSEvent.mouseLocation)
        guard isFullscreen || pointerInsideWindow else {
            return false
        }

        // High-level AppKit gesture events (.magnify, .swipe, .rotate, .beginGesture, .endGesture)
        // are always consumed while the cursor is inside the active Quickmote window or fullscreen
        // so macOS never fires system gestures alongside Ubuntu's native libinput gestures.
        if type.rawValue != Self.gestureEventTypeRaw {
            return true
        }

        // CGEvent type 29 carries BOTH raw NSTouch frames and private macOS Dock/Mission Control/
        // Spaces fluid-swipe events (which either have nil NSEvent conversion or empty allTouches()).
        guard let nsEvent = NSEvent(cgEvent: event) else {
            return true
        }

        let allIndirect = nsEvent.allTouches().filter { $0.type == .indirect }
        if allIndirect.isEmpty {
            // Private macOS Dock / Spaces / Mission Control gesture control event -> swallow!
            return true
        }

        let touching = allIndirect.filter { !$0.phase.intersection(.touching).isEmpty }
        if touching.count >= 2 {
            let samples = TrackpadTouchIdentityMapper.shared.mapIndirectTouches(Array(touching))
            handleTrackpadTouches(samples)
            return true
        }

        if touchpadTracker.isMultitouchActive {
            let samples = TrackpadTouchIdentityMapper.shared.mapIndirectTouches(Array(touching))
            handleTrackpadTouches(samples)
            return true
        }

        return false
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
        guard state.inputEnabled, state.inputCaptureActive else {
            return event
        }
        if let eventWindow = event.window, let targetWindow = window, eventWindow !== targetWindow {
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
        if let eventWindow = event.window, let targetWindow = window, eventWindow !== targetWindow {
            return event
        }
        if state.touchpadPassthroughEnabled && event.hasPreciseScrollingDeltas {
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

    private func setupMenuBar() {
        let mainMenu = NSMenu()

        // Application menu
        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()
        let quitItem = NSMenuItem(
            title: "Quit QuickmoteViewer",
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q"
        )
        appMenu.addItem(quitItem)
        appMenuItem.submenu = appMenu
        mainMenu.addItem(appMenuItem)

        // View menu
        let viewMenuItem = NSMenuItem()
        let viewMenu = NSMenu(title: "View")

        let toggleHudItem = NSMenuItem(
            title: "Toggle Diagnostics",
            action: #selector(toggleDiagnosticsAction),
            keyEquivalent: "d"
        )
        toggleHudItem.keyEquivalentModifierMask = [.control, .option]
        toggleHudItem.target = self
        viewMenu.addItem(toggleHudItem)

        let toggleLangItem = NSMenuItem(
            title: "Switch Language (EN/PL)",
            action: #selector(toggleLanguageAction),
            keyEquivalent: "l"
        )
        toggleLangItem.keyEquivalentModifierMask = [.control, .option]
        toggleLangItem.target = self
        viewMenu.addItem(toggleLangItem)

        if state.inputEnabled {
            let toggleInputItem = NSMenuItem(
                title: "Toggle Keyboard Capture",
                action: #selector(toggleInputCaptureAction),
                keyEquivalent: "\u{1B}"
            )
            toggleInputItem.keyEquivalentModifierMask = [.control, .option]
            toggleInputItem.target = self
            viewMenu.addItem(toggleInputItem)
        }

        viewMenuItem.submenu = viewMenu
        mainMenu.addItem(viewMenuItem)

        NSApp.mainMenu = mainMenu
    }
}
