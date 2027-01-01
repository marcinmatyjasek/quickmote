import Foundation

/// Visual and input-gating overlay state for a remote viewer window during transient
/// reconnects or terminal session termination.
public enum ReconnectOverlayState: Equatable, Sendable {
    case active
    case dimmedReconnecting(reason: String)
    case hostLocked
    case revoked
    case processExited

    /// Returns `true` when the remote canvas should be dimmed and overlaid with a status card.
    public var isDimmed: Bool {
        self != .active
    }

    /// Returns `true` when stale pointer/keyboard/touchpad input must be blocked.
    public var blocksInput: Bool {
        self != .active
    }

    /// Returns `true` only during transient reconnects; terminal states stop retries safely.
    public var allowsRetry: Bool {
        if case .dimmedReconnecting = self {
            return true
        }
        return false
    }

    /// Returns `true` when the user can cancel an in-progress reconnect attempt.
    public var canCancel: Bool {
        if case .dimmedReconnecting = self {
            return true
        }
        return false
    }

    /// Dimming scrim opacity applied over the video canvas (`0.0` = full 100% brightness).
    public var dimmingOpacity: Double {
        switch self {
        case .active:
            return 0.0
        case .dimmedReconnecting:
            return 0.55
        case .hostLocked, .revoked, .processExited:
            return 0.85
        }
    }
}
