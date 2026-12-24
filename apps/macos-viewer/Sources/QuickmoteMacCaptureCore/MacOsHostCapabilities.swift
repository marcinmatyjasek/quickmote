import Foundation

/// Comparable semantic macOS operating system version (`major.minor.patch`).
public struct OsVersion: Comparable, Equatable, Hashable, Codable, Sendable {
    public let major: Int
    public let minor: Int
    public let patch: Int

    public init(major: Int, minor: Int, patch: Int = 0) {
        self.major = major
        self.minor = minor
        self.patch = patch
    }

    public init(_ version: OperatingSystemVersion) {
        self.major = version.majorVersion
        self.minor = version.minorVersion
        self.patch = version.patchVersion
    }

    public static func < (lhs: OsVersion, rhs: OsVersion) -> Bool {
        if lhs.major != rhs.major { return lhs.major < rhs.major }
        if lhs.minor != rhs.minor { return lhs.minor < rhs.minor }
        return lhs.patch < rhs.patch
    }

    public var formattedString: String {
        patch > 0 ? "\(major).\(minor).\(patch)" : "\(major).\(minor)"
    }
}

/// Runtime macOS version gating for ScreenCaptureKit single-window Seamless Apps host features
/// while keeping Remote Desktop compatible with macOS 13.0+.
public struct MacOsHostCapabilities: Equatable, Sendable {
    public static let minimumRemoteDesktopVersion = OsVersion(major: 13, minor: 0, patch: 0)
    public static let minimumSeamlessAppsHostVersion = OsVersion(major: 14, minor: 2, patch: 0)

    /// Known Quickmote bundle identifiers excluded from single-window enumeration so Quickmote
    /// never captures or exposes its own viewer/capture surfaces recursively.
    public static let excludedQuickmoteBundleIds: Set<String> = [
        "io.quickmote.app",
        "io.quickmote.viewer",
        "io.quickmote.maccapture",
    ]

    public let osVersion: OsVersion
    public let remoteDesktopSupported: Bool
    public let seamlessAppsHostSupported: Bool
    public let includeChildWindowsSupported: Bool
    public let ignoreShadowsSingleWindowSupported: Bool
    public let screenshotManagerSupported: Bool
    public let coreAudioProcessTapSupported: Bool

    public static func forVersion(_ version: OsVersion) -> MacOsHostCapabilities {
        let desktop = version >= minimumRemoteDesktopVersion
        let apps = version >= minimumSeamlessAppsHostVersion
        return MacOsHostCapabilities(
            osVersion: version,
            remoteDesktopSupported: desktop,
            seamlessAppsHostSupported: apps,
            includeChildWindowsSupported: apps,
            ignoreShadowsSingleWindowSupported: apps,
            screenshotManagerSupported: apps,
            coreAudioProcessTapSupported: apps
        )
    }

    public static var current: MacOsHostCapabilities {
        forVersion(OsVersion(ProcessInfo.processInfo.operatingSystemVersion))
    }

    /// Returns `true` if a window owned by `bundleIdentifier` belongs to Quickmote itself and must
    /// be excluded from Seamless Apps host window enumeration.
    public static func shouldExcludeWindow(
        bundleIdentifier: String?,
        ownBundleIdentifier: String? = Bundle.main.bundleIdentifier
    ) -> Bool {
        guard let raw = bundleIdentifier?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty
        else {
            return false
        }
        let normalized = raw.lowercased()
        if excludedQuickmoteBundleIds.contains(normalized) {
            return true
        }
        if let own = ownBundleIdentifier?.trimmingCharacters(in: .whitespacesAndNewlines),
           !own.isEmpty,
           normalized == own.lowercased()
        {
            return true
        }
        return false
    }
}
