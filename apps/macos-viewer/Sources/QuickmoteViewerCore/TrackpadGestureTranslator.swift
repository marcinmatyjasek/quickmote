import Foundation

/// Discrete lifecycle phase for a macOS trackpad gesture, decoupled from AppKit `NSEvent.Phase`.
public enum TrackpadGesturePhase: Equatable, Sendable {
    case began
    case changed
    case ended
    case cancelled
    case discrete
}

/// Output action produced by `TrackpadGestureTranslator` for emission over the existing
/// `QM3I` reliable input pipe without changing the Quickmote wire protocol.
public enum TrackpadGestureAction: Equatable, Sendable {
    case key(macKeycode: UInt16, state: InputKeyState, modifiers: InputModifiers)
    case scroll(dx120: Int32, dy120: Int32)
}

/// Translates macOS trackpad gestures (pinch-to-zoom, two-finger Smart Zoom, and three-finger
/// swipes) into standard Linux/GNOME keyboard and `Ctrl + Scroll` actions.
///
/// Stateful only for active pinch gestures (accumulating fractional magnification deltas and
/// tracking whether synthetic `Ctrl` is currently held so it is always released cleanly).
public struct TrackpadGestureTranslator: Sendable {
    /// Carbon virtual keycode constants matching `quickmote_input::keymap::mac`.
    public enum MacKeycode {
        public static let ansi0: UInt16 = 0x1D
        public static let command: UInt16 = 0x37
        public static let option: UInt16 = 0x3A
        public static let control: UInt16 = 0x3B
        public static let leftArrow: UInt16 = 0x7B
        public static let rightArrow: UInt16 = 0x7C
    }

    /// Magnification delta required to emit one `Ctrl + Scroll` zoom notch (~8% pinch).
    public static let pinchStepThreshold: Double = 0.08

    /// Scroll delta in 1/120th wheel units per zoom step (matches one discrete Wayland wheel step).
    public static let zoomScrollStepUnits: Int32 = 60

    private var pinchAccumulator: Double = 0.0
    private var pinchCtrlHeld: Bool = false

    public init() {}

    /// Returns `true` while a synthetic `Ctrl` press from an active pinch gesture is held.
    public var isPinchCtrlHeld: Bool {
        pinchCtrlHeld
    }

    /// Handles a macOS two-finger pinch (`NSEvent.type == .magnify`).
    ///
    /// Positive `magnification` zooms in (`Ctrl + scroll up`, positive `dy120`);
    /// negative `magnification` zooms out (`Ctrl + scroll down`, negative `dy120`).
    public mutating func handleMagnify(
        magnification: Double,
        phase: TrackpadGesturePhase
    ) -> [TrackpadGestureAction] {
        var actions: [TrackpadGestureAction] = []

        switch phase {
        case .began:
            pinchAccumulator = 0.0
            if magnification.isFinite && magnification != 0.0 {
                appendPinchDelta(magnification, into: &actions)
            }
        case .changed:
            if magnification.isFinite && magnification != 0.0 {
                appendPinchDelta(magnification, into: &actions)
            }
        case .ended, .cancelled:
            if phase == .ended && magnification.isFinite && magnification != 0.0 {
                appendPinchDelta(magnification, into: &actions)
            }
            pinchAccumulator = 0.0
            releasePinchCtrlIfHeld(into: &actions)
        case .discrete:
            if magnification.isFinite && magnification != 0.0 {
                appendPinchDelta(magnification, into: &actions)
            }
            pinchAccumulator = 0.0
            releasePinchCtrlIfHeld(into: &actions)
        }

        return actions
    }

    /// Handles macOS two-finger double-tap Smart Zoom (`NSEvent.type == .smartMagnify`).
    ///
    /// Emits `Ctrl + 0` to reset zoom to 100% across Linux browsers, editors, and document viewers.
    public mutating func handleSmartMagnify() -> [TrackpadGestureAction] {
        var actions: [TrackpadGestureAction] = []
        releasePinchCtrlIfHeld(into: &actions)
        pinchAccumulator = 0.0

        actions.append(.key(macKeycode: MacKeycode.control, state: .pressed, modifiers: .control))
        actions.append(.key(macKeycode: MacKeycode.ansi0, state: .pressed, modifiers: .control))
        actions.append(.key(macKeycode: MacKeycode.ansi0, state: .released, modifiers: .control))
        actions.append(.key(macKeycode: MacKeycode.control, state: .released, modifiers: []))
        return actions
    }

    /// Handles macOS three-finger swipe (`NSEvent.type == .swipe`).
    ///
    /// - Vertical swipe (`deltaY != 0`): taps `Super` (`VK_COMMAND`) to toggle GNOME Overview.
    /// - Horizontal swipe (`deltaX != 0`): switches GNOME workspaces (`Ctrl + Alt + Left/Right`),
    ///   or navigates Back/Forward (`Alt + Left/Right`) when `optionHeld` is `true`.
    public mutating func handleSwipe(
        deltaX: Double,
        deltaY: Double,
        optionHeld: Bool = false
    ) -> [TrackpadGestureAction] {
        guard deltaX.isFinite, deltaY.isFinite else {
            return []
        }

        var actions: [TrackpadGestureAction] = []
        releasePinchCtrlIfHeld(into: &actions)
        pinchAccumulator = 0.0

        let absX = abs(deltaX)
        let absY = abs(deltaY)
        guard absX > 0.0 || absY > 0.0 else {
            return actions
        }

        if absY >= absX {
            // Swipe up or down -> standalone Super tap toggles GNOME Activities Overview.
            actions.append(.key(macKeycode: MacKeycode.command, state: .pressed, modifiers: .command))
            actions.append(.key(macKeycode: MacKeycode.command, state: .released, modifiers: []))
            return actions
        }

        // AppKit swipe deltaX < 0 is a swipe to the left (advance to next workspace / forward);
        // deltaX > 0 is a swipe to the right (return to previous workspace / back).
        let arrowKey = deltaX < 0.0 ? MacKeycode.rightArrow : MacKeycode.leftArrow
        if optionHeld {
            actions.append(.key(macKeycode: MacKeycode.option, state: .pressed, modifiers: .option))
            actions.append(.key(macKeycode: arrowKey, state: .pressed, modifiers: .option))
            actions.append(.key(macKeycode: arrowKey, state: .released, modifiers: .option))
            actions.append(.key(macKeycode: MacKeycode.option, state: .released, modifiers: []))
        } else {
            let ctrlAlt: InputModifiers = [.control, .option]
            actions.append(.key(macKeycode: MacKeycode.control, state: .pressed, modifiers: .control))
            actions.append(.key(macKeycode: MacKeycode.option, state: .pressed, modifiers: ctrlAlt))
            actions.append(.key(macKeycode: arrowKey, state: .pressed, modifiers: ctrlAlt))
            actions.append(.key(macKeycode: arrowKey, state: .released, modifiers: ctrlAlt))
            actions.append(.key(macKeycode: MacKeycode.option, state: .released, modifiers: .control))
            actions.append(.key(macKeycode: MacKeycode.control, state: .released, modifiers: []))
        }

        return actions
    }

    /// Cancels any in-progress gesture (e.g., on focus loss or capture pause), guaranteeing that
    /// synthetic `Ctrl` is never left pressed on the remote host.
    public mutating func cancelActiveGestures() -> [TrackpadGestureAction] {
        pinchAccumulator = 0.0
        var actions: [TrackpadGestureAction] = []
        releasePinchCtrlIfHeld(into: &actions)
        return actions
    }

    private mutating func appendPinchDelta(
        _ magnification: Double,
        into actions: inout [TrackpadGestureAction]
    ) {
        if (pinchAccumulator > 0.0 && magnification < 0.0)
            || (pinchAccumulator < 0.0 && magnification > 0.0)
        {
            pinchAccumulator = 0.0
        }
        pinchAccumulator += magnification

        let steps = Int((pinchAccumulator / Self.pinchStepThreshold).rounded(.towardZero))
        guard steps != 0 else {
            return
        }
        pinchAccumulator -= Double(steps) * Self.pinchStepThreshold

        if !pinchCtrlHeld {
            pinchCtrlHeld = true
            actions.append(.key(macKeycode: MacKeycode.control, state: .pressed, modifiers: .control))
        }

        let clampedSteps = Int32(max(-8, min(8, steps)))
        actions.append(.scroll(dx120: 0, dy120: clampedSteps * Self.zoomScrollStepUnits))
    }

    private mutating func releasePinchCtrlIfHeld(into actions: inout [TrackpadGestureAction]) {
        guard pinchCtrlHeld else {
            return
        }
        pinchCtrlHeld = false
        actions.append(.key(macKeycode: MacKeycode.control, state: .released, modifiers: []))
    }
}
