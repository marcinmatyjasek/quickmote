import Foundation

/// Default primary action when opening a device from the manager.
public enum DevicePrimaryAction: String, Codable, CaseIterable, Equatable, Sendable {
    case desktop
    case apps
    case details
    case remembered
}

/// Initial top-level tab shown when opening the Quickmote manager window.
public enum AppStartupTab: String, Codable, CaseIterable, Equatable, Sendable {
    case devices
    case apps
    case workspaces
}

/// Collection filter for segmenting owned vs shared devices.
public enum DeviceCollectionFilter: String, Codable, CaseIterable, Equatable, Sendable {
    case all
    case myDevices = "my-devices"
    case sharedWithMe = "shared-with-me"
}

/// Preferred scaling behavior for remote desktop and Seamless Apps windows.
public enum ViewerScaleMode: String, Codable, CaseIterable, Equatable, Sendable {
    case fit
    case native
    case fill
}

/// Single launchable or running application entry across paired remote hosts.
public struct CatalogAppEntry: Codable, Equatable, Identifiable, Hashable, Sendable {
    public var id: String { "\(hostDeviceId)::\(appId)" }
    public let appId: String
    public let name: String
    public let hostDeviceId: String
    public let hostName: String
    public let osKind: String
    public var pinned: Bool
    public var running: Bool
    public var recent: Bool
    public var hidden: Bool
    public var manual: Bool
    public var groupIds: [String]
    public var launchPolicy: String
    public var pinOrder: Int?

    public init(
        appId: String,
        name: String,
        hostDeviceId: String,
        hostName: String,
        osKind: String,
        pinned: Bool = false,
        running: Bool = false,
        recent: Bool = false,
        hidden: Bool = false,
        manual: Bool = false,
        groupIds: [String] = [],
        launchPolicy: String = "allowed",
        pinOrder: Int? = nil
    ) {
        self.appId = appId
        self.name = name
        self.hostDeviceId = hostDeviceId
        self.hostName = hostName
        self.osKind = osKind
        self.pinned = pinned
        self.running = running
        self.recent = recent
        self.hidden = hidden
        self.manual = manual
        self.groupIds = groupIds
        self.launchPolicy = launchPolicy
        self.pinOrder = pinOrder
    }

    /// Returns `false` when the host policy marks this app as revoked, inaccessible, or denied.
    public var isAccessible: Bool {
        switch launchPolicy.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "revoked", "inaccessible", "denied", "blocked", "none":
            return false
        default:
            return true
        }
    }

    enum CodingKeys: String, CodingKey {
        case appId = "app_id"
        case name
        case hostDeviceId = "host_device_id"
        case hostName = "host_name"
        case osKind = "os_kind"
        case pinned
        case running
        case recent
        case hidden
        case manual
        case groupIds = "group_ids"
        case launchPolicy = "launch_policy"
        case pinOrder = "pin_order"
    }
}

/// Catalog sub-view selector inside the Apps tab.
public enum CatalogViewFilter: String, Codable, CaseIterable, Identifiable, Equatable, Sendable {
    case pinned
    case running
    case recent
    case all

    public var id: String { rawValue }
}

/// Visual layout toggle for the Apps catalog.
public enum CatalogLayoutMode: String, Codable, CaseIterable, Equatable, Sendable {
    case list
    case grid
}

/// Query parameters for `CatalogFilterEngine.filter(_:query:)`.
public struct CatalogQuery: Equatable, Sendable {
    public var view: CatalogViewFilter
    public var searchText: String
    public var hostDeviceId: String?
    public var groupId: String?
    public var osKind: String?
    public var includeHidden: Bool

    public init(
        view: CatalogViewFilter = .all,
        searchText: String = "",
        hostDeviceId: String? = nil,
        groupId: String? = nil,
        osKind: String? = nil,
        includeHidden: Bool = false
    ) {
        self.view = view
        self.searchText = searchText
        self.hostDeviceId = hostDeviceId
        self.groupId = groupId
        self.osKind = osKind
        self.includeHidden = includeHidden
    }
}

/// High-throughput deterministic filter, pinning, reordering, and hiding engine for catalogs
/// containing >= 500 entries. Never exposes revoked or inaccessible entries.
public enum CatalogFilterEngine {
    /// Prefers `.pinned` once at least one accessible non-hidden pinned app exists; otherwise
    /// falls back to `.running` if any app is running, or `.all`.
    public static func recommendedInitialView(for entries: [CatalogAppEntry]) -> CatalogViewFilter {
        let visible = entries.filter { $0.isAccessible && !$0.hidden }
        if visible.contains(where: \.pinned) {
            return .pinned
        }
        if visible.contains(where: \.running) {
            return .running
        }
        return .all
    }

    public static func filter(_ entries: [CatalogAppEntry], query: CatalogQuery) -> [CatalogAppEntry] {
        let needle = query.searchText
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
        let hostFilter = query.hostDeviceId?.trimmingCharacters(in: .whitespacesAndNewlines)
        let groupFilter = query.groupId?.trimmingCharacters(in: .whitespacesAndNewlines)
        let osFilter = query.osKind?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        var matched: [CatalogAppEntry] = []
        matched.reserveCapacity(entries.count)

        for entry in entries {
            // Security invariant: never return inaccessible or revoked entries in any view.
            guard entry.isAccessible else { continue }
            if !query.includeHidden && entry.hidden { continue }

            switch query.view {
            case .pinned:
                guard entry.pinned else { continue }
            case .running:
                guard entry.running else { continue }
            case .recent:
                guard entry.recent else { continue }
            case .all:
                break
            }

            if let hostFilter, !hostFilter.isEmpty, entry.hostDeviceId != hostFilter {
                continue
            }
            if let groupFilter, !groupFilter.isEmpty, !entry.groupIds.contains(groupFilter) {
                continue
            }
            if let osFilter, !osFilter.isEmpty, entry.osKind.lowercased() != osFilter {
                continue
            }
            if !needle.isEmpty {
                let fields = [entry.name, entry.appId, entry.hostName, entry.osKind]
                let matchesNeedle = fields.contains {
                    $0.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
                        .contains(needle)
                }
                if !matchesNeedle { continue }
            }

            matched.append(entry)
        }

        if query.view == .pinned {
            matched.sort { lhs, rhs in
                let leftOrder = lhs.pinOrder ?? Int.max
                let rightOrder = rhs.pinOrder ?? Int.max
                if leftOrder != rightOrder {
                    return leftOrder < rightOrder
                }
                return lhs.name.localizedCaseInsensitiveCompare(rhs.name) == .orderedAscending
            }
        }

        return matched
    }

    public static func togglePin(appId: String, hostDeviceId: String, in entries: inout [CatalogAppEntry]) {
        guard let idx = entries.firstIndex(where: { $0.appId == appId && $0.hostDeviceId == hostDeviceId }) else {
            return
        }
        if entries[idx].pinned {
            entries[idx].pinned = false
            entries[idx].pinOrder = nil
        } else {
            let nextOrder = (entries.compactMap(\.pinOrder).max() ?? -1) + 1
            entries[idx].pinned = true
            entries[idx].pinOrder = nextOrder
        }
    }

    public static func reorderPinned(
        appId: String,
        hostDeviceId: String,
        toIndex destination: Int,
        in entries: inout [CatalogAppEntry]
    ) {
        var pinnedIndices = entries.indices.filter {
            entries[$0].pinned && entries[$0].isAccessible && !entries[$0].hidden
        }
        pinnedIndices.sort { lhs, rhs in
            let lo = entries[lhs].pinOrder ?? lhs
            let ro = entries[rhs].pinOrder ?? rhs
            return lo < ro
        }

        guard let currentPos = pinnedIndices.firstIndex(where: {
            entries[$0].appId == appId && entries[$0].hostDeviceId == hostDeviceId
        }) else {
            return
        }

        let movedEntryIndex = pinnedIndices.remove(at: currentPos)
        let clampedDestination = max(0, min(destination, pinnedIndices.count))
        pinnedIndices.insert(movedEntryIndex, at: clampedDestination)

        for (order, entryIndex) in pinnedIndices.enumerated() {
            entries[entryIndex].pinOrder = order
        }
    }

    public static func setHidden(
        _ hidden: Bool,
        appId: String,
        hostDeviceId: String,
        in entries: inout [CatalogAppEntry]
    ) {
        guard let idx = entries.firstIndex(where: { $0.appId == appId && $0.hostDeviceId == hostDeviceId }) else {
            return
        }
        entries[idx].hidden = hidden
    }
}

/// Six guided permission presets presented during pairing and device access editing.
public enum PermissionPresetChoice: String, Codable, CaseIterable, Identifiable, Equatable, Sendable {
    case myDevices = "my-devices"
    case desktopOnly = "desktop-only"
    case appsOnly = "apps-only"
    case selectedApps = "selected-apps"
    case viewOnly = "view-only"
    case custom = "custom"

    public var id: String { rawValue }

    /// Canonical CLI token passed to `quickmote-cli access --preset <token>`.
    public var cliToken: String { rawValue }

    public var defaultPermissionSet: PermissionSet {
        switch self {
        case .myDevices, .desktopOnly, .custom:
            return .mvpDefault
        case .appsOnly, .selectedApps:
            // Rollback-safe: Apps-only and Selected Apps must never grant legacy Desktop `view`.
            return PermissionSet(view: false, control: false, clipboard: false)
        case .viewOnly:
            return .viewOnly
        }
    }

    /// Logical grant identifiers required by this preset so UI can display ONLY missing grants.
    public var requiredGrants: [String] {
        switch self {
        case .myDevices:
            return ["view", "control", "clipboard", "desktop", "apps"]
        case .desktopOnly:
            return ["view", "control", "clipboard", "desktop"]
        case .appsOnly:
            return ["view", "control", "clipboard", "apps"]
        case .selectedApps:
            return ["view", "control", "apps.selected"]
        case .viewOnly:
            return ["view"]
        case .custom:
            return ["view"]
        }
    }

    /// Returns only the grants required by this preset that are absent from `existing`.
    public func missingGrants(given existing: Set<String>) -> [String] {
        let normalized = Set(existing.map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() })
        return requiredGrants.filter { !normalized.contains($0.lowercased()) }
    }

    public func title(for language: AppLanguage) -> String {
        let s = AppStrings.forLanguage(language)
        switch self {
        case .myDevices: return s.presetMyDevicesTitle
        case .desktopOnly: return s.presetDesktopOnlyTitle
        case .appsOnly: return s.presetAppsOnlyTitle
        case .selectedApps: return s.presetSelectedAppsTitle
        case .viewOnly: return s.presetViewOnlyTitle
        case .custom: return s.presetCustomTitle
        }
    }

    public func description(for language: AppLanguage) -> String {
        let s = AppStrings.forLanguage(language)
        switch self {
        case .myDevices: return s.presetMyDevicesDesc
        case .desktopOnly: return s.presetDesktopOnlyDesc
        case .appsOnly: return s.presetAppsOnlyDesc
        case .selectedApps: return s.presetSelectedAppsDesc
        case .viewOnly: return s.presetViewOnlyDesc
        case .custom: return s.presetCustomDesc
        }
    }
}

/// Remote host capability summary reported during device discovery or capability negotiation.
public struct HostCapabilitiesSummary: Codable, Equatable, Sendable {
    public let desktopSupported: Bool
    public let appsSupported: Bool
    public let protocolVersion: Int
    public let independentSessionsLimited: Bool
    public let macOsAppsHostSupported: Bool
    public let osKind: String?
    public let osVersion: String?
    public let missingPermissions: [String]

    public init(
        desktopSupported: Bool = true,
        appsSupported: Bool = true,
        protocolVersion: Int = 2,
        independentSessionsLimited: Bool = false,
        macOsAppsHostSupported: Bool = true,
        osKind: String? = nil,
        osVersion: String? = nil,
        missingPermissions: [String] = []
    ) {
        self.desktopSupported = desktopSupported
        self.appsSupported = appsSupported
        self.protocolVersion = protocolVersion
        self.independentSessionsLimited = independentSessionsLimited
        self.macOsAppsHostSupported = macOsAppsHostSupported
        self.osKind = osKind
        self.osVersion = osVersion
        self.missingPermissions = missingPermissions
    }

    enum CodingKeys: String, CodingKey {
        case desktopSupported = "desktop_supported"
        case appsSupported = "apps_supported"
        case protocolVersion = "protocol_version"
        case independentSessionsLimited = "independent_sessions_limited"
        case macOsAppsHostSupported = "macos_apps_host_supported"
        case osKind = "os_kind"
        case osVersion = "os_version"
        case missingPermissions = "missing_permissions"
    }
}

/// Structured host capability notice explaining why Seamless Apps or multi-session features
/// are gated, limited, or unavailable on a specific device.
public enum HostCapabilityNotice: Equatable, Sendable {
    case olderPeer
    case missingPermission(missing: [String])
    case macOs13AppsHostUnsupported(osVersion: String)
    case offline
    case independentSessionsLimited

    public static func evaluate(
        device: DeviceEntry,
        capabilities: HostCapabilitiesSummary?
    ) -> HostCapabilityNotice? {
        guard device.online else {
            return .offline
        }
        guard let caps = capabilities else {
            return nil
        }
        if caps.osKind?.lowercased() == "macos" && !caps.macOsAppsHostSupported {
            return .macOs13AppsHostUnsupported(osVersion: caps.osVersion ?? "13")
        }
        if caps.protocolVersion < 2 || (!caps.appsSupported && caps.desktopSupported) {
            return .olderPeer
        }
        if !caps.missingPermissions.isEmpty {
            return .missingPermission(missing: caps.missingPermissions)
        }
        if caps.independentSessionsLimited {
            return .independentSessionsLimited
        }
        return nil
    }

    public func title(in strings: AppStrings) -> String {
        switch self {
        case .olderPeer:
            return strings.noticeOlderPeerTitle
        case .missingPermission:
            return strings.noticeMissingPermissionTitle
        case .macOs13AppsHostUnsupported:
            return strings.noticeMacOs13AppsTitle
        case .offline:
            return strings.noticeOfflineTitle
        case .independentSessionsLimited:
            return strings.noticeLimitedSessionsTitle
        }
    }

    public func detail(in strings: AppStrings) -> String {
        switch self {
        case .olderPeer:
            return strings.noticeOlderPeerDesc
        case .missingPermission(let missing):
            if missing.isEmpty {
                return strings.noticeMissingPermissionDesc
            }
            return "\(strings.noticeMissingPermissionDesc) (\(missing.joined(separator: ", ")))"
        case .macOs13AppsHostUnsupported(let version):
            return "\(strings.noticeMacOs13AppsDesc) (macOS \(version))"
        case .offline:
            return strings.noticeOfflineDesc
        case .independentSessionsLimited:
            return strings.noticeLimitedSessionsDesc
        }
    }
}

/// Single remote target inside a saved multi-app workspace.
public struct WorkspaceTarget: Codable, Equatable, Identifiable, Hashable, Sendable {
    public let id: String
    public let hostDeviceId: String
    public let appId: String
    public let displayName: String
    public let mode: String

    public init(
        id: String = UUID().uuidString,
        hostDeviceId: String,
        appId: String,
        displayName: String,
        mode: String = "app"
    ) {
        self.id = id
        self.hostDeviceId = hostDeviceId
        self.appId = appId
        self.displayName = displayName
        self.mode = mode
    }
}

/// Saved multi-app / multi-host workspace summary.
public struct WorkspaceSummary: Codable, Equatable, Identifiable, Sendable {
    public var id: String { workspaceId }
    public let workspaceId: String
    public var name: String
    public var targets: [WorkspaceTarget]
    public var suppressIncompleteWarning: Bool

    public init(
        workspaceId: String,
        name: String,
        targets: [WorkspaceTarget],
        suppressIncompleteWarning: Bool = false
    ) {
        self.workspaceId = workspaceId
        self.name = name
        self.targets = targets
        self.suppressIncompleteWarning = suppressIncompleteWarning
    }

    enum CodingKeys: String, CodingKey {
        case workspaceId = "workspace_id"
        case name
        case targets
        case suppressIncompleteWarning = "suppress_incomplete_warning"
    }
}

/// Action taken when the user presses `Command+Q` inside the macOS Quickmote app.
public enum CommandQAction: Equatable, Sendable {
    case closeFocusedRemoteWindow
    case terminateApplication
}

/// Pure safety policy guaranteeing `Command+Q` NEVER terminates Quickmote, the host server,
/// or sibling windows while a remote Seamless Apps or viewer window is the key window — even
/// when keyboard capture is released or the session is view-only.
public enum CommandQPolicy {
    public static func decide(
        isKeyWindowRemoteViewer: Bool,
        inputCaptureActive: Bool,
        viewOnly: Bool
    ) -> CommandQAction {
        _ = inputCaptureActive
        _ = viewOnly
        return isKeyWindowRemoteViewer ? .closeFocusedRemoteWindow : .terminateApplication
    }
}
