import Foundation

public enum GesturePermission: Equatable, Sendable {
    case accessibility
    case inputMonitoring
}

/// Active macOS `CGEventTap` state used to block local macOS system gestures (Mission Control,
/// Spaces, App Exposé, Show Desktop, Launchpad, Quick Look) while controlling a remote desktop.
public enum GestureInterceptionState: Equatable, Sendable {
    /// The user turned off gesture capture in preferences.
    case disabled
    /// Capture is inactive or the tap failed even though access was granted.
    case unavailable
    case needsPermission(GesturePermission)
    /// Session-level `CGEventTap` (`.cgSessionEventTap`) is active and swallowing macOS system gestures.
    case sessionTap
    /// HID-level `CGEventTap` (`.cghidEventTap`) is active and swallowing macOS system gestures before WindowServer.
    case hidTap

    /// Returns `true` when macOS system gestures are actively blocked while the viewer is focused.
    public var isBlockingMacOsGestures: Bool {
        switch self {
        case .disabled, .unavailable, .needsPermission:
            return false
        case .sessionTap, .hidTap:
            return true
        }
    }

    public var missingPermission: GesturePermission? {
        if case .needsPermission(let permission) = self { return permission }
        return nil
    }

    /// Only attempt a filtering tap with Accessibility. A working filter is sufficient even
    /// when macOS reports that the separate listen-only permission is absent.
    public static func probe(
        accessibilityGranted: Bool,
        inputMonitoringGranted: @autoclosure () -> Bool,
        enabledTap: () -> GestureInterceptionState?
    ) -> GestureInterceptionState {
        guard accessibilityGranted else { return .needsPermission(.accessibility) }
        if let tap = enabledTap(), tap.isBlockingMacOsGestures { return tap }
        return inputMonitoringGranted() ? .unavailable : .needsPermission(.inputMonitoring)
    }
}

/// Decision returned by [`TouchpadEventTapPolicy.decide(_:)`] for a single tapped macOS `CGEvent`.
public enum TapEventDecision: Equatable, Sendable {
    /// Leave the event untouched so macOS / AppKit processes it normally.
    case passThrough
    /// Swallow the event (return `nil` from `CGEventTapCallBack`) without emitting touchpad contacts.
    case consumeOnly
    /// Forward the indirect trackpad touches to the remote host and swallow the event from macOS.
    case forwardTouchesAndConsume
}

/// Pure, AppKit-free snapshot of a tapped macOS gesture event and current viewer window state.
public struct TouchpadTapEventInput: Equatable, Sendable {
    public let eventTypeRaw: UInt32
    public let hasNSEvent: Bool
    public let subtypeRaw: Int16
    public let indirectTouchCount: Int
    public let touchingCount: Int
    public let isMultitouchActive: Bool
    public let windowIsKey: Bool
    public let inputEnabled: Bool
    public let inputCaptureActive: Bool
    public let touchpadPassthroughEnabled: Bool
    public let isFullscreen: Bool
    public let pointerInsideWindow: Bool

    public init(
        eventTypeRaw: UInt32,
        hasNSEvent: Bool,
        subtypeRaw: Int16,
        indirectTouchCount: Int,
        touchingCount: Int,
        isMultitouchActive: Bool,
        windowIsKey: Bool,
        inputEnabled: Bool,
        inputCaptureActive: Bool,
        touchpadPassthroughEnabled: Bool,
        isFullscreen: Bool,
        pointerInsideWindow: Bool
    ) {
        self.eventTypeRaw = eventTypeRaw
        self.hasNSEvent = hasNSEvent
        self.subtypeRaw = subtypeRaw
        self.indirectTouchCount = indirectTouchCount
        self.touchingCount = touchingCount
        self.isMultitouchActive = isMultitouchActive
        self.windowIsKey = windowIsKey
        self.inputEnabled = inputEnabled
        self.inputCaptureActive = inputCaptureActive
        self.touchpadPassthroughEnabled = touchpadPassthroughEnabled
        self.isFullscreen = isFullscreen
        self.pointerInsideWindow = pointerInsideWindow
    }
}

/// Pure policy determining which macOS `CGEvent` gesture frames are swallowed so local macOS
/// system gestures (Mission Control, Spaces, Swipe, Rotate, Look Up) never trigger alongside
/// remote desktop gestures.
public enum TouchpadEventTapPolicy {
    // Raw `NSEvent.EventType` / `CGEventType` values on macOS.
    public static let rotateEventTypeRaw: UInt32 = 18
    public static let beginGestureEventTypeRaw: UInt32 = 19
    public static let endGestureEventTypeRaw: UInt32 = 20
    public static let gestureEventTypeRaw: UInt32 = 29
    public static let magnifyEventTypeRaw: UInt32 = 30
    public static let swipeEventTypeRaw: UInt32 = 31
    public static let smartMagnifyEventTypeRaw: UInt32 = 32
    public static let quickLookEventTypeRaw: UInt32 = 33

    /// Bitmask passed to `CGEvent.tapCreate` covering all macOS trackpad gesture events plus
    /// Force Click / 3-finger tap Quick Look so no local macOS gesture leaks during remote sessions.
    public static let gestureEventMask: UInt64 =
        (UInt64(1) << UInt64(rotateEventTypeRaw))
        | (UInt64(1) << UInt64(beginGestureEventTypeRaw))
        | (UInt64(1) << UInt64(endGestureEventTypeRaw))
        | (UInt64(1) << UInt64(gestureEventTypeRaw))
        | (UInt64(1) << UInt64(magnifyEventTypeRaw))
        | (UInt64(1) << UInt64(swipeEventTypeRaw))
        | (UInt64(1) << UInt64(quickLookEventTypeRaw))

    /// Evaluates whether the viewer's `CGEventTap` should pass through, swallow, or forward+swallow
    /// a tapped gesture event.
    public static func decide(_ input: TouchpadTapEventInput) -> TapEventDecision {
        guard input.windowIsKey,
              input.inputEnabled,
              input.inputCaptureActive,
              input.isFullscreen || input.pointerInsideWindow
        else {
            return .passThrough
        }

        guard input.eventTypeRaw < 64, gestureEventMask & (1 << input.eventTypeRaw) != 0 else {
            // This includes smart magnify, which the local monitor translates to Ctrl+0.
            return .passThrough
        }

        if input.eventTypeRaw != gestureEventTypeRaw {
            if input.touchpadPassthroughEnabled {
                return .consumeOnly
            }
            // In fallback gesture mode, block Rotate and Quick Look at the tap level while allowing
            // Magnify/Swipe/Begin/End to reach the local monitor for TrackpadGestureTranslator.
            switch input.eventTypeRaw {
            case rotateEventTypeRaw, quickLookEventTypeRaw:
                return .consumeOnly
            default:
                return .passThrough
            }
        }

        // CGEvent type 29 carries BOTH raw indirect NSTouch frames (subtype == 0) and private macOS
        // Dock / Mission Control / Spaces / Show Desktop / Launchpad fluid-swipe events (nil NSEvent,
        // non-zero subtype, or empty indirect touches). Always swallow private system gesture events
        // in both native passthrough and fallback modes.
        if !input.hasNSEvent || input.subtypeRaw != 0 || input.indirectTouchCount == 0 {
            return .consumeOnly
        }

        // Preserve the local two-finger scroll/pinch path when only shortcuts are negotiated.
        let minimumContacts = input.touchpadPassthroughEnabled ? 2 : 3
        if input.touchingCount >= minimumContacts || input.isMultitouchActive {
            return .forwardTouchesAndConsume
        }

        return .passThrough
    }
}
