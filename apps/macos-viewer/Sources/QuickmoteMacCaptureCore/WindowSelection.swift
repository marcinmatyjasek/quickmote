import Foundation

/// Metadata describing a candidate macOS application window evaluated by `--find-window`.
public struct AppWindowCandidate: Equatable, Sendable {
    public let windowId: UInt32
    public let ownerPid: Int32
    public let bundleIdentifier: String
    public let applicationName: String
    public let title: String?
    public let windowLayer: Int
    public let isOnScreen: Bool
    public let alpha: Double
    public let sharingState: Int
    public let x: Double
    public let y: Double
    public let width: Double
    public let height: Double
    public let intersectsAnyDisplay: Bool

    public init(
        windowId: UInt32,
        ownerPid: Int32,
        bundleIdentifier: String,
        applicationName: String,
        title: String?,
        windowLayer: Int,
        isOnScreen: Bool,
        alpha: Double = 1.0,
        sharingState: Int = 1,
        x: Double,
        y: Double,
        width: Double,
        height: Double,
        intersectsAnyDisplay: Bool = true
    ) {
        self.windowId = windowId
        self.ownerPid = ownerPid
        self.bundleIdentifier = bundleIdentifier
        self.applicationName = applicationName
        self.title = title
        self.windowLayer = windowLayer
        self.isOnScreen = isOnScreen
        self.alpha = alpha
        self.sharingState = sharingState
        self.x = x
        self.y = y
        self.width = width
        self.height = height
        self.intersectsAnyDisplay = intersectsAnyDisplay
    }

    /// Returns `true` when the window carries a non-whitespace window title.
    public var hasNonEmptyTitle: Bool {
        guard let title else { return false }
        return !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// Window bounding-box area in CoreGraphics display points.
    public var area: Double {
        width * height
    }
}

/// Deterministic filtering, ranking, and dimension sizing rules for single-window macOS Seamless
/// Apps capture (`--find-window` and `--window-id`).
public enum AppWindowSelection {
    /// Minimum logical window width in CoreGraphics points to exclude AppKit internal helpers
    /// (such as `64x64` focus-proxy windows and `66x20` badge windows).
    public static let minimumWidth: Double = 120.0

    /// Minimum logical window height in CoreGraphics points to exclude menu-bar strips (`5120x30`)
    /// and internal `64x64` helper windows.
    public static let minimumHeight: Double = 80.0

    /// Filters and ranks candidate macOS windows matching `query` (bundle ID or application name)
    /// in descending order of capture suitability while preserving off-Space (e.g. Desktop 2)
    /// windows when no on-screen window exists.
    ///
    /// Ranking priority:
    /// 1. `isOnScreen == true` strictly beats `isOnScreen == false`.
    /// 2. `hasNonEmptyTitle == true` strictly beats `hasNonEmptyTitle == false` (ensuring real
    ///    titled windows on another macOS Space beat untitled AppKit `500x500` phantom windows).
    /// 3. Larger window area (`width * height`).
    /// 4. Higher `windowId` as a deterministic tie-breaker.
    public static func filterAndRank(
        candidates: [AppWindowCandidate],
        query: String,
        excludedWindowIds: Set<UInt32> = [],
        ownBundleIdentifier: String? = Bundle.main.bundleIdentifier
    ) -> [AppWindowCandidate] {
        let normalizedQuery = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let queryBase = normalizedQuery.hasSuffix(".app")
            ? String(normalizedQuery.dropLast(4))
            : normalizedQuery
        guard !queryBase.isEmpty else {
            return []
        }

        let eligible = candidates.filter { candidate in
            guard candidate.windowId > 0, candidate.ownerPid > 0 else { return false }
            guard candidate.windowLayer == 0 else { return false }
            guard !excludedWindowIds.contains(candidate.windowId) else { return false }
            guard candidate.x.isFinite, candidate.y.isFinite,
                  candidate.width.isFinite, candidate.height.isFinite
            else {
                return false
            }
            guard candidate.width >= minimumWidth, candidate.height >= minimumHeight else {
                return false
            }
            guard candidate.alpha.isFinite, candidate.alpha > 0.0 else {
                return false
            }
            // CoreGraphics `kCGWindowSharingNone` == 0 indicates an uncapturable window.
            guard candidate.sharingState != 0 else {
                return false
            }
            guard candidate.intersectsAnyDisplay else {
                return false
            }
            if MacOsHostCapabilities.shouldExcludeWindow(
                bundleIdentifier: candidate.bundleIdentifier,
                ownBundleIdentifier: ownBundleIdentifier
            ) {
                return false
            }

            let bundleLower = candidate.bundleIdentifier
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            let nameLower = candidate.applicationName
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            return bundleLower == normalizedQuery || nameLower == queryBase
        }

        return eligible.sorted { lhs, rhs in
            if lhs.isOnScreen != rhs.isOnScreen {
                return lhs.isOnScreen && !rhs.isOnScreen
            }
            if lhs.hasNonEmptyTitle != rhs.hasNonEmptyTitle {
                return lhs.hasNonEmptyTitle && !rhs.hasNonEmptyTitle
            }
            if lhs.area != rhs.area {
                return lhs.area > rhs.area
            }
            return lhs.windowId > rhs.windowId
        }
    }

    /// Selects the highest-ranked eligible macOS application window for `query`, or `nil` if none
    /// match.
    public static func selectBest(
        candidates: [AppWindowCandidate],
        query: String,
        excludedWindowIds: Set<UInt32> = [],
        ownBundleIdentifier: String? = Bundle.main.bundleIdentifier
    ) -> AppWindowCandidate? {
        filterAndRank(
            candidates: candidates,
            query: query,
            excludedWindowIds: excludedWindowIds,
            ownBundleIdentifier: ownBundleIdentifier
        ).first
    }

    /// Computes capped pixel dimensions for single-window ScreenCaptureKit + VideoToolbox capture,
    /// clamping backing scale so oversized Retina windows remain within `maxDimension` and
    /// aligning to even 4:2:0 dimensions when `requireEven` is `true`.
    public static func singleWindowCaptureDimensions(
        frameWidth: Double,
        frameHeight: Double,
        scale: Double,
        requestedWidth: UInt32,
        requestedHeight: UInt32,
        maxDimension: Double,
        requireEven: Bool
    ) -> (width: UInt32, height: UInt32) {
        let clampedScale: Double
        let safeScale = scale.isFinite && scale > 0.0 ? scale : 1.0
        let safeMax = maxDimension.isFinite && maxDimension >= 2.0 ? maxDimension : 4096.0
        let maxSide = max(frameWidth, frameHeight, 1.0)
        clampedScale = min(safeScale, safeMax / maxSide)

        let rawW: Int
        let rawH: Int
        if requestedWidth > 0 {
            rawW = Int(requestedWidth)
        } else {
            rawW = max(2, Int((frameWidth * clampedScale).rounded()))
        }
        if requestedHeight > 0 {
            rawH = Int(requestedHeight)
        } else {
            rawH = max(2, Int((frameHeight * clampedScale).rounded()))
        }

        let finalW = requireEven ? max(2, rawW & ~1) : max(1, rawW)
        let finalH = requireEven ? max(2, rawH & ~1) : max(1, rawH)
        return (UInt32(finalW), UInt32(finalH))
    }
}
