import Foundation

/// Local viewer actions that may be triggered via host-side keyboard shortcuts.
public enum LocalShortcutAction: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case toggleDiagnostics
    case releaseKeyboardCapture
    case toggleFullscreen
    case toggleLanguage
    case endSession
}

/// Key + modifier combination bound to a `LocalShortcutAction`.
public struct ShortcutBinding: Equatable, Hashable, Codable, Sendable {
    public let key: String
    public let modifiers: InputModifiers

    public init(key: String, modifiers: InputModifiers) {
        self.key = ShortcutBinding.normalizeKey(key)
        self.modifiers = ShortcutBinding.normalizeModifiers(modifiers)
    }

    internal static func normalizeKey(_ raw: String) -> String {
        if raw == "\u{1B}" {
            return "escape"
        }
        let lower = raw.lowercased()
        if lower == "esc" {
            return "escape"
        }
        return lower
    }

    internal static func normalizeModifiers(_ modifiers: InputModifiers) -> InputModifiers {
        var normalized = modifiers.intersection([.shift, .control, .option, .command])
        if modifiers.contains(.rightOption) {
            normalized.insert(.option)
        }
        return normalized
    }
}

/// Profile of local macOS viewer shortcuts designed never to collide with remote typing,
/// Polish Right-Option (`AltGr`) diacritics, or terminal shortcuts such as `Ctrl+C`
/// when keyboard input capture is active.
public struct LocalShortcutProfile: Equatable, Sendable {
    public static let `default` = LocalShortcutProfile()

    private var bindings: [LocalShortcutAction: ShortcutBinding]

    public init(bindings: [LocalShortcutAction: ShortcutBinding]? = nil) {
        var resolved: [LocalShortcutAction: ShortcutBinding] = [
            .toggleDiagnostics: ShortcutBinding(key: "d", modifiers: [.control, .option]),
            .releaseKeyboardCapture: ShortcutBinding(key: "escape", modifiers: [.control, .option]),
            .toggleFullscreen: ShortcutBinding(key: "f", modifiers: [.control, .option]),
            .toggleLanguage: ShortcutBinding(key: "l", modifiers: [.control, .option]),
            .endSession: ShortcutBinding(key: "q", modifiers: [.control, .option]),
        ]
        if let bindings {
            for (action, binding) in bindings {
                resolved[action] = binding
            }
        }
        self.bindings = resolved
    }

    /// Returns the currently configured binding for `action`.
    public func binding(for action: LocalShortcutAction) -> ShortcutBinding {
        bindings[action] ?? LocalShortcutProfile.default.bindings[action]!
    }

    /// Returns a copy of this profile with `action` rebound to `binding`.
    public func withOverride(
        action: LocalShortcutAction,
        binding: ShortcutBinding
    ) -> LocalShortcutProfile {
        var copy = self
        copy.bindings[action] = binding
        return copy
    }

    /// Matches a key event against local viewer shortcuts.
    ///
    /// - Parameters:
    ///   - key: Key string (e.g. `"d"`, `"escape"`, `"\u{1B}"`, `"f"`, `"l"`, `"q"`).
    ///   - modifiers: Active modifier bitmask.
    ///   - inputCaptureActive: `true` when keyboard input is currently captured for the remote host.
    ///     Plain `D` (with optional `Shift`) toggles diagnostics ONLY when `inputCaptureActive` is `false`.
    public func match(
        key: String,
        modifiers: InputModifiers,
        inputCaptureActive: Bool
    ) -> LocalShortcutAction? {
        let normalizedKey = ShortcutBinding.normalizeKey(key)
        let normalizedModifiers = ShortcutBinding.normalizeModifiers(modifiers)

        for action in LocalShortcutAction.allCases {
            if let binding = bindings[action],
               binding.key == normalizedKey,
               binding.modifiers == normalizedModifiers
            {
                return action
            }
        }

        // Preserve M2 ergonomics: plain `D` (or `Shift+D`) toggles diagnostics when
        // keyboard capture is inactive/released, without intercepting remote typing.
        if !inputCaptureActive,
           normalizedKey == "d",
           normalizedModifiers.isEmpty || normalizedModifiers == .shift
        {
            return .toggleDiagnostics
        }

        return nil
    }
}
