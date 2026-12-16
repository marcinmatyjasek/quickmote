import Foundation

/// A single raw indirect trackpad contact sample in macOS bottom-left normalized coordinates (`0.0...1.0`).
public struct RawTrackpadTouch: Equatable, Sendable {
    public let id: Int
    public let normalizedX: Double
    public let normalizedY: Double

    public init(id: Int, normalizedX: Double, normalizedY: Double) {
        self.id = id
        self.normalizedX = normalizedX
        self.normalizedY = normalizedY
    }
}

/// Pure, AppKit-free state machine that tracks multitouch trackpad contacts, assigns stable
/// `0..<5` multitouch slots, flips macOS bottom-left Y coordinates to Linux top-left `0...65535`,
/// and enforces zero cursor fighting between 1-finger absolute pointer movement and >=2-finger gestures.
public struct TouchpadContactTracker: Equatable, Sendable {
    public private(set) var isMultitouchActive: Bool = false
    private var idToSlot: [Int: UInt8] = [:]

    public init() {}

    /// Updates the tracker with the currently touching indirect contacts.
    ///
    /// - Returns:
    ///   - `nil` when idle and fewer than 2 fingers are touching (single-finger movement stays on absolute pointer).
    ///   - A non-empty `[TouchpadContact]` sorted by `slot` when 2 or more fingers are touching (capped at 5).
    ///   - An explicit empty `[]` lift frame once when transitioning from active multitouch (`>= 2`)
    ///     down to `< 2` fingers so Linux `libinput` finishes the gesture immediately without dragging.
    public mutating func update(touching: [RawTrackpadTouch]) -> [TouchpadContact]? {
        var uniqueTouches: [RawTrackpadTouch] = []
        uniqueTouches.reserveCapacity(touching.count)
        var presentIds: Set<Int> = []
        for sample in touching {
            if presentIds.insert(sample.id).inserted {
                uniqueTouches.append(sample)
            }
        }

        if uniqueTouches.count < 2 {
            idToSlot.removeAll(keepingCapacity: true)
            if isMultitouchActive {
                isMultitouchActive = false
                return []
            }
            return nil
        }

        isMultitouchActive = true

        // Free slots belonging to lifted touches first so newly arrived fingers can reuse them.
        idToSlot = idToSlot.filter { presentIds.contains($0.key) }

        var usedSlotMask: UInt8 = 0
        for slot in idToSlot.values {
            usedSlotMask |= (1 << slot)
        }

        var contacts: [TouchpadContact] = []
        contacts.reserveCapacity(min(uniqueTouches.count, InputPipeConstants.maxTouchpadContacts))

        for sample in uniqueTouches {
            let slot: UInt8
            if let existing = idToSlot[sample.id] {
                slot = existing
            } else if let allocated = Self.lowestFreeSlot(in: usedSlotMask) {
                idToSlot[sample.id] = allocated
                usedSlotMask |= (1 << allocated)
                slot = allocated
            } else {
                // Already at the 5-contact protocol limit.
                continue
            }

            contacts.append(
                TouchpadContact(
                    slot: slot,
                    xNorm: Self.normalizeX(sample.normalizedX),
                    yNorm: Self.normalizeY(sample.normalizedY)
                )
            )
        }

        contacts.sort { $0.slot < $1.slot }
        return contacts
    }

    /// Cancels any active multitouch gesture (e.g., on focus loss, capture release, or `touchesCancelled`).
    ///
    /// - Returns: `[]` if multitouch was active so the remote host receives an explicit lift frame;
    ///   otherwise `nil`.
    public mutating func cancel() -> [TouchpadContact]? {
        idToSlot.removeAll(keepingCapacity: true)
        if isMultitouchActive {
            isMultitouchActive = false
            return []
        }
        return nil
    }

    private static func lowestFreeSlot(in usedMask: UInt8) -> UInt8? {
        for slot in UInt8(0)..<UInt8(InputPipeConstants.maxTouchpadContacts) {
            if (usedMask & (1 << slot)) == 0 {
                return slot
            }
        }
        return nil
    }

    private static func normalizeX(_ x: Double) -> UInt16 {
        guard x.isFinite else { return 0 }
        let clamped = min(max(x, 0.0), 1.0)
        return UInt16((clamped * 65_535.0).rounded())
    }

    private static func normalizeY(_ y: Double) -> UInt16 {
        guard y.isFinite else { return 0 }
        let clamped = min(max(y, 0.0), 1.0)
        return UInt16(((1.0 - clamped) * 65_535.0).rounded())
    }
}
