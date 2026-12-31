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

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        appId = try container.decode(String.self, forKey: .appId)
        name = try container.decode(String.self, forKey: .name)
        hostDeviceId = try container.decodeIfPresent(String.self, forKey: .hostDeviceId) ?? ""
        hostName = try container.decodeIfPresent(String.self, forKey: .hostName) ?? ""
        osKind = try container.decodeIfPresent(String.self, forKey: .osKind) ?? ""
        pinned = try container.decodeIfPresent(Bool.self, forKey: .pinned) ?? false
        running = try container.decodeIfPresent(Bool.self, forKey: .running) ?? false
        recent = try container.decodeIfPresent(Bool.self, forKey: .recent) ?? false
        hidden = try container.decodeIfPresent(Bool.self, forKey: .hidden) ?? false
        manual = try container.decodeIfPresent(Bool.self, forKey: .manual) ?? false
        groupIds = try container.decodeIfPresent([String].self, forKey: .groupIds) ?? []
        launchPolicy = try container.decodeIfPresent(String.self, forKey: .launchPolicy) ?? "allowed"
        pinOrder = try container.decodeIfPresent(Int.self, forKey: .pinOrder)
    }
}

/// Capability support object emitted in `quickmote-cli apps catalog --json`.
public struct CapabilitySupportStatus: Codable, Equatable, Sendable {
    public let status: String
    public let helper: String?
    public let reasonEn: String?
    public let reasonPl: String?

    public var isSupported: Bool {
        status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "supported"
    }

    enum CodingKeys: String, CodingKey {
        case status
        case helper
        case reasonEn = "reason_en"
        case reasonPl = "reason_pl"
    }
}

/// Raw capabilities object emitted inside `quickmote-cli apps catalog --json`.
public struct RawCatalogCapabilities: Decodable, Equatable, Sendable {
    public let osFamily: String?
    public let osKind: String?
    public let osVersion: String?
    public let appsHostSupported: Bool?
    public let desktopHostSupported: Bool?
    public let defaultSessionOwnership: String?
    public let protocolVersion: Int?
    public let independentSessions: CapabilitySupportStatus?
    public let independentSessionsSupported: Bool?
    public let existingWindowEnumerate: CapabilitySupportStatus?
    public let existingWindowEnumerateSupported: Bool?
    public let missingPermissions: [String]?

    enum CodingKeys: String, CodingKey {
        case osFamily = "os_family"
        case osKind = "os_kind"
        case osVersion = "os_version"
        case appsHostSupported = "apps_host_supported"
        case desktopHostSupported = "desktop_host_supported"
        case defaultSessionOwnership = "default_session_ownership"
        case protocolVersion = "protocol_version"
        case independentSessions = "independent_sessions"
        case independentSessionsSupported = "independent_sessions_supported"
        case existingWindowEnumerate = "existing_window_enumerate"
        case existingWindowEnumerateSupported = "existing_window_enumerate_supported"
        case missingPermissions = "missing_permissions"
    }

    func normalizedOsKind() -> String? {
        if let kind = osKind?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !kind.isEmpty {
            return kind
        }
        guard let family = osFamily?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !family.isEmpty else {
            return nil
        }
        if family.hasPrefix("linux") { return "linux" }
        if family.hasPrefix("macos") { return "macos" }
        if family.hasPrefix("windows") { return "windows" }
        return family
    }

    func toHostCapabilitiesSummary() -> HostCapabilitiesSummary {
        let resolvedOsKind = normalizedOsKind()
        let appsHost = appsHostSupported ?? true
        let desktopHost = desktopHostSupported ?? true
        let indepSupported: Bool
        if let explicit = independentSessionsSupported {
            indepSupported = explicit
        } else if let status = independentSessions {
            indepSupported = status.isSupported
        } else if let ownership = defaultSessionOwnership?.lowercased() {
            indepSupported = (ownership == "independent")
        } else {
            indepSupported = true
        }
        let existingEnumSupported: Bool
        if let explicit = existingWindowEnumerateSupported {
            existingEnumSupported = explicit
        } else if let status = existingWindowEnumerate {
            existingEnumSupported = status.isSupported
        } else {
            existingEnumSupported = true
        }
        let macOsApps = (resolvedOsKind == "macos") ? appsHost : true
        return HostCapabilitiesSummary(
            desktopSupported: desktopHost,
            appsSupported: appsHost,
            protocolVersion: protocolVersion ?? 2,
            independentSessionsLimited: !indepSupported,
            macOsAppsHostSupported: macOsApps,
            osKind: resolvedOsKind,
            osVersion: osVersion,
            missingPermissions: missingPermissions ?? [],
            appsHostSupported: appsHost,
            independentSessionsSupported: indepSupported,
            existingWindowEnumerateSupported: existingEnumSupported
        )
    }
}

/// Top-level JSON response emitted by `quickmote-cli apps catalog --json`.
public struct CatalogAppsResponse: Decodable, Equatable, Sendable {
    public let schemaVersion: Int?
    public let apps: [CatalogAppEntry]
    public let capabilities: RawCatalogCapabilities?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case apps
        case capabilities
    }
}

/// Parsed output of `CatalogResponseParser.parse(data:fallbackHostId:fallbackHostName:)`.
public struct ParsedCatalogResult: Equatable, Sendable {
    public let apps: [CatalogAppEntry]
    public let capabilities: HostCapabilitiesSummary?

    public init(apps: [CatalogAppEntry], capabilities: HostCapabilitiesSummary?) {
        self.apps = apps
        self.capabilities = capabilities
    }
}

/// Pure parser for `quickmote-cli apps catalog --json` payloads.
public enum CatalogResponseParser {
    public static func parse(
        data: Data,
        fallbackHostId: String,
        fallbackHostName: String
    ) throws -> ParsedCatalogResult {
        let decoded = try JSONDecoder().decode(CatalogAppsResponse.self, from: data)
        let caps = decoded.capabilities?.toHostCapabilitiesSummary()
        let fallbackOs = caps?.osKind ?? "unknown"

        let normalizedApps = decoded.apps.map { entry -> CatalogAppEntry in
            let rawHostId = entry.hostDeviceId.trimmingCharacters(in: .whitespacesAndNewlines)
            let resolvedHostId = (rawHostId.isEmpty || (rawHostId == "local" && !fallbackHostId.isEmpty))
                ? fallbackHostId
                : rawHostId
            let rawHostName = entry.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
            let trimmedFallbackHostName = fallbackHostName.trimmingCharacters(in: .whitespacesAndNewlines)
            let useFallbackHostName = (rawHostName.isEmpty
                || rawHostName.caseInsensitiveCompare("quickmote-host") == .orderedSame)
                && !trimmedFallbackHostName.isEmpty
            let resolvedHostName = useFallbackHostName
                ? trimmedFallbackHostName
                : (rawHostName.isEmpty ? fallbackHostName : rawHostName)
            let rawOs = entry.osKind.trimmingCharacters(in: .whitespacesAndNewlines)
            let resolvedOs = rawOs.isEmpty ? fallbackOs : rawOs

            if resolvedHostId == entry.hostDeviceId
                && resolvedHostName == entry.hostName
                && resolvedOs == entry.osKind
            {
                return entry
            }
            return CatalogAppEntry(
                appId: entry.appId,
                name: entry.name,
                hostDeviceId: resolvedHostId,
                hostName: resolvedHostName,
                osKind: resolvedOs,
                pinned: entry.pinned,
                running: entry.running,
                recent: entry.recent,
                hidden: entry.hidden,
                manual: entry.manual,
                groupIds: entry.groupIds,
                launchPolicy: entry.launchPolicy,
                pinOrder: entry.pinOrder
            )
        }

        return ParsedCatalogResult(apps: normalizedApps, capabilities: caps)
    }
}

/// Maps raw CLI catalog/launch errors into clear, actionable EN/PL user notices.
public enum CatalogNoticeFormatter {
    public static func format(errorMessage: String, language: AppLanguage) -> String {
        let strings = AppStrings.forLanguage(language)
        let trimmed = errorMessage.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = trimmed.lowercased()

        if lower.contains("linux app exited during startup") {
            return strings.catalogAppExitedNotice
        }
        if lower.contains("linux app executable could not be found") {
            return strings.catalogAppExecutableMissingNotice
        }
        if lower.contains("isolated linux app session") {
            return strings.catalogIsolationFailedNotice
        }
        if lower.contains("locate the macos app window") {
            return strings.catalogWindowMissingNotice
        }

        if lower.contains("unauthorized")
            || lower.contains("permission")
            || lower.contains("denied")
            || lower.contains("forbidden")
            || lower.contains("preset")
            || lower.contains("capability")
            || lower.contains("not permitted")
        {
            return strings.catalogPermissionDeniedNotice
        }

        if lower.contains("protocol")
            || lower.contains("unsupported")
            || lower.contains("older")
            || lower.contains("version")
            || lower.contains("unimplemented")
            || lower.contains("unknown request")
            || lower.contains("unknown command")
        {
            return strings.catalogOlderPeerNotice
        }

        if lower.contains("refused")
            || lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("unreachable")
            || lower.contains("no route")
            || lower.contains("offline")
        {
            return strings.catalogUnreachableNotice
        }

        return trimmed.isEmpty ? strings.catalogUnreachableNotice : trimmed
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

    /// Replaces catalog entries for `forHostId` while preserving user-local `pinned`, `pinOrder`,
    /// and `hidden` state on matching `(hostDeviceId, appId)` pairs.
    public static func mergeRemoteCatalog(
        existing: [CatalogAppEntry],
        incoming: [CatalogAppEntry],
        forHostId hostId: String
    ) -> [CatalogAppEntry] {
        var priorByKey: [String: CatalogAppEntry] = [:]
        var retained: [CatalogAppEntry] = []
        retained.reserveCapacity(existing.count + incoming.count)

        for entry in existing {
            if entry.hostDeviceId == hostId {
                priorByKey[entry.id] = entry
            } else {
                retained.append(entry)
            }
        }

        for var item in incoming {
            let effectiveHostId = item.hostDeviceId.isEmpty ? hostId : item.hostDeviceId
            let lookupKey = "\(effectiveHostId)::\(item.appId)"
            if let prior = priorByKey[lookupKey] {
                item.pinned = prior.pinned
                item.pinOrder = prior.pinOrder
                item.hidden = prior.hidden
            }
            retained.append(item)
        }

        return retained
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
    public let appsHostSupported: Bool
    public let independentSessionsSupported: Bool
    public let existingWindowEnumerateSupported: Bool

    public init(
        desktopSupported: Bool = true,
        appsSupported: Bool = true,
        protocolVersion: Int = 2,
        independentSessionsLimited: Bool = false,
        macOsAppsHostSupported: Bool = true,
        osKind: String? = nil,
        osVersion: String? = nil,
        missingPermissions: [String] = [],
        appsHostSupported: Bool? = nil,
        independentSessionsSupported: Bool? = nil,
        existingWindowEnumerateSupported: Bool = true
    ) {
        self.desktopSupported = desktopSupported
        self.appsSupported = appsSupported
        self.protocolVersion = protocolVersion
        self.independentSessionsLimited = independentSessionsLimited
        self.macOsAppsHostSupported = macOsAppsHostSupported
        self.osKind = osKind
        self.osVersion = osVersion
        self.missingPermissions = missingPermissions
        self.appsHostSupported = appsHostSupported ?? appsSupported
        self.independentSessionsSupported = independentSessionsSupported ?? !independentSessionsLimited
        self.existingWindowEnumerateSupported = existingWindowEnumerateSupported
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
        case appsHostSupported = "apps_host_supported"
        case independentSessionsSupported = "independent_sessions_supported"
        case existingWindowEnumerateSupported = "existing_window_enumerate_supported"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        desktopSupported = try container.decodeIfPresent(Bool.self, forKey: .desktopSupported) ?? true
        appsSupported = try container.decodeIfPresent(Bool.self, forKey: .appsSupported) ?? true
        protocolVersion = try container.decodeIfPresent(Int.self, forKey: .protocolVersion) ?? 2
        independentSessionsLimited = try container.decodeIfPresent(Bool.self, forKey: .independentSessionsLimited) ?? false
        macOsAppsHostSupported = try container.decodeIfPresent(Bool.self, forKey: .macOsAppsHostSupported) ?? true
        osKind = try container.decodeIfPresent(String.self, forKey: .osKind)
        osVersion = try container.decodeIfPresent(String.self, forKey: .osVersion)
        missingPermissions = try container.decodeIfPresent([String].self, forKey: .missingPermissions) ?? []
        appsHostSupported = try container.decodeIfPresent(Bool.self, forKey: .appsHostSupported) ?? appsSupported
        independentSessionsSupported = try container.decodeIfPresent(Bool.self, forKey: .independentSessionsSupported) ?? !independentSessionsLimited
        existingWindowEnumerateSupported = try container.decodeIfPresent(Bool.self, forKey: .existingWindowEnumerateSupported) ?? true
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

/// Semantic color tint palette for remote application badges in the Apps catalog and Workspaces.
public enum AppBadgeTint: String, CaseIterable, Equatable, Hashable, Sendable {
    case blue
    case indigo
    case slate
    case teal
    case orange
    case purple
    case green
    case coral
}

/// Visual badge metadata resolved purely from a remote application's display name and identifier.
public struct AppBadgeStyle: Equatable, Hashable, Sendable {
    /// SF Symbol name when matched to a recognizable application category; `nil` for monogram badges.
    public let symbolName: String?
    /// Single uppercase fallback monogram character derived from the application's name or ID.
    public let monogram: String
    /// Tasteful semantic tint for the rounded squircle background and glyph.
    public let tint: AppBadgeTint

    public init(symbolName: String?, monogram: String, tint: AppBadgeTint) {
        self.symbolName = symbolName
        self.monogram = monogram
        self.tint = tint
    }

    /// Resolves a deterministic SF Symbol category badge (or crisp 1-letter monogram fallback)
    /// from an app's display name and identifier.
    public static func resolve(name: String, appId: String) -> AppBadgeStyle {
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedId = appId.trimmingCharacters(in: .whitespacesAndNewlines)
        let monogram = resolveMonogram(name: trimmedName, appId: trimmedId)

        let lowerName = trimmedName.lowercased()
        let lowerId = trimmedId.lowercased()
        let combined = "\(lowerName) \(lowerId)"
        let tokens = tokenize(lowerName).union(tokenize(lowerId))

        // 1. Web Browsers
        if matchesAnyToken(tokens, [
            "firefox", "zen", "chrome", "chromium", "helium", "safari", "edge", "msedge",
            "brave", "vivaldi", "opera", "arc", "epiphany", "librewolf", "waterfox",
            "floorp", "browser", "przegladarka", "przeglądarka", "torbrowser",
        ]) || matchesAnyPhrase(combined, ["zen browser", "zen_browser", "zen-browser", "microsoft-edge", "google-chrome", "tor browser"]) {
            return AppBadgeStyle(symbolName: "globe", monogram: monogram, tint: .blue)
        }

        // 2. Terminals & Shells
        if matchesAnyToken(tokens, [
            "terminal", "ptyxis", "kitty", "alacritty", "warp", "iterm", "iterm2",
            "wezterm", "ghostty", "konsole", "tilix", "terminator", "foot", "kgx",
            "tmux", "hyper", "tabby", "rio", "xterm", "urxvt", "sakura",
        ]) || matchesAnyPhrase(combined, ["gnome-console", "gnome.console", "gnome-terminal", "gnome.terminal", "xfce4-terminal"]) {
            return AppBadgeStyle(symbolName: "terminal", monogram: monogram, tint: .slate)
        }

        // 3. Code Editors & IDEs
        if matchesAnyToken(tokens, [
            "zed", "vscode", "vscodium", "codium", "xcode", "cursor", "windsurf",
            "sublime", "neovim", "nvim", "gvim", "emacs", "intellij", "pycharm",
            "webstorm", "clion", "goland", "rider", "rubymine", "phpstorm", "datagrip",
            "jetbrains", "qtcreator", "kdevelop", "eclipse", "netbeans", "lapce",
            "helix", "code", "visualstudio", "positron", "fleet",
        ]) || matchesAnyPhrase(combined, ["vs code", "visual studio", "android studio", "sublime text"]) {
            return AppBadgeStyle(symbolName: "chevron.left.forwardslash.chevron.right", monogram: monogram, tint: .indigo)
        }

        // 4. App Stores / Package Centers
        if matchesAnyToken(tokens, [
            "bazaar", "appcenter", "appstore", "flathub", "discover", "store", "sklep",
        ]) || matchesAnyPhrase(combined, [
            "app center", "app store", "software center", "gnome-software", "gnome.software",
            "snap-store", "snap store", "centrum aplikacji", "discover",
        ]) {
            return AppBadgeStyle(symbolName: "bag", monogram: monogram, tint: .teal)
        }

        // 5. File Managers
        if matchesAnyToken(tokens, [
            "files", "nautilus", "finder", "dolphin", "thunar", "nemo", "caja",
            "pcmanfm", "krusader", "yazi", "pliki", "ranger",
        ]) || matchesAnyPhrase(combined, ["file manager", "menedżer plików", "menedzer plikow"]) {
            return AppBadgeStyle(symbolName: "folder", monogram: monogram, tint: .blue)
        }

        // 6. Calculators
        if matchesAnyToken(tokens, [
            "calculator", "kalkulator", "kcalc", "qalculate", "speedcrunch", "galculator",
        ]) {
            return AppBadgeStyle(symbolName: "plus.forwardslash.minus", monogram: monogram, tint: .orange)
        }

        // 7. Clocks & Timers
        if matchesAnyToken(tokens, [
            "clock", "clocks", "zegar", "zegary", "kclock", "pomodoro", "timer",
        ]) {
            return AppBadgeStyle(symbolName: "clock", monogram: monogram, tint: .orange)
        }

        // 8. Messaging, Chat & AI Assistants
        if matchesAnyToken(tokens, [
            "slack", "slackmacgap", "discord", "messages", "wiadomosci", "wiadomości",
            "claude", "telegram", "signal", "whatsapp", "element", "teams", "chatgpt",
            "messenger", "thunderbird", "mail", "poczta", "geary", "evolution", "zulip",
        ]) {
            return AppBadgeStyle(symbolName: "message", monogram: monogram, tint: .purple)
        }

        // 9. Notes, Text Editors & Documents
        if matchesAnyToken(tokens, [
            "notes", "notatki", "textedit", "gedit", "kate", "kwrite", "obsidian",
            "notion", "logseq", "typora", "joplin", "simplenote", "bear", "writer",
            "libreoffice", "pages", "apostrophe", "marktext", "text", "markdown",
            "texteditor",
        ]) || matchesAnyPhrase(combined, ["text editor", "text-editor", "edytor tekstu", "gnome.texteditor"]) {
            return AppBadgeStyle(symbolName: "doc.text", monogram: monogram, tint: .green)
        }

        // 10. Disk Utilities & System Monitors
        if matchesAnyToken(tokens, [
            "disk", "disks", "diskutility", "dyski", "dysk", "dyskowe", "baobab", "gparted",
            "monitor", "systemmonitor", "missioncenter", "htop", "btop", "ksysguard",
        ]) || matchesAnyPhrase(combined, [
            "system monitor", "system-monitor", "activity monitor", "monitor systemu",
            "mission center", "disk usage", "analizator dysku",
        ]) {
            return AppBadgeStyle(symbolName: "chart.pie", monogram: monogram, tint: .teal)
        }

        // 11. Settings, Preferences & Network
        if matchesAnyToken(tokens, [
            "settings", "ustawienia", "preferencje", "preferences", "systempreferences",
            "network", "siec", "sieć", "tweaks", "dconf", "blueman", "bluetooth",
            "pavucontrol", "printer", "printers", "controlcenter",
        ]) || matchesAnyPhrase(combined, [
            "control-center", "control center", "system settings", "nm-connection-editor",
        ]) {
            return AppBadgeStyle(symbolName: "gearshape", monogram: monogram, tint: .slate)
        }

        // Fallback: crisp 1-letter monogram with deterministic tint
        let fallbackPalette: [AppBadgeTint] = [.blue, .indigo, .teal, .green, .orange, .purple, .coral]
        let hash = fnv1a64("\(lowerName)|\(lowerId)")
        let tint = fallbackPalette[Int(hash % UInt64(fallbackPalette.count))]
        return AppBadgeStyle(symbolName: nil, monogram: monogram, tint: tint)
    }

    private static func resolveMonogram(name: String, appId: String) -> String {
        for source in [name, appId] {
            if let char = source.first(where: { $0.isLetter || $0.isNumber }) {
                return String(char).uppercased()
            }
        }
        return "A"
    }

    private static func tokenize(_ value: String) -> Set<String> {
        var result: Set<String> = []
        var current = ""
        for scalar in value.unicodeScalars {
            if CharacterSet.alphanumerics.contains(scalar) {
                current.unicodeScalars.append(scalar)
            } else if !current.isEmpty {
                result.insert(current)
                current = ""
            }
        }
        if !current.isEmpty {
            result.insert(current)
        }
        return result
    }

    private static func matchesAnyToken(_ tokens: Set<String>, _ candidates: [String]) -> Bool {
        for candidate in candidates where tokens.contains(candidate) {
            return true
        }
        return false
    }

    private static func matchesAnyPhrase(_ text: String, _ phrases: [String]) -> Bool {
        for phrase in phrases where text.contains(phrase) {
            return true
        }
        return false
    }

    /// Deterministic 64-bit FNV-1a hash so fallback tints stay stable across runs.
    private static func fnv1a64(_ text: String) -> UInt64 {
        var hash: UInt64 = 0xcbf29ce484222325
        for byte in text.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x100000001b3
        }
        return hash
    }
}

/// Single remote target inside a saved multi-app workspace.
public struct WorkspaceTarget: Codable, Equatable, Identifiable, Hashable, Sendable {
    public let id: String
    public let hostDeviceId: String
    public let appId: String
    public let displayName: String
    public let mode: String
    public let hostName: String?

    public init(
        id: String = UUID().uuidString,
        hostDeviceId: String,
        appId: String,
        displayName: String,
        mode: String = "app",
        hostName: String? = nil
    ) {
        self.id = id
        self.hostDeviceId = hostDeviceId
        self.appId = appId
        self.displayName = displayName
        self.mode = mode
        self.hostName = hostName
    }

    /// Creates a `WorkspaceTarget` from a catalog entry using a deterministic target identity.
    public init(entry: CatalogAppEntry) {
        self.init(
            id: WorkspaceEngine.targetKey(hostDeviceId: entry.hostDeviceId, appId: entry.appId),
            hostDeviceId: entry.hostDeviceId,
            appId: entry.appId,
            displayName: entry.name,
            mode: "app",
            hostName: entry.hostName.isEmpty ? nil : entry.hostName
        )
    }

    enum CodingKeys: String, CodingKey {
        case id
        case hostDeviceId
        case appId
        case displayName
        case mode
        case hostName
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        hostDeviceId = try container.decode(String.self, forKey: .hostDeviceId)
        appId = try container.decode(String.self, forKey: .appId)
        displayName = try container.decode(String.self, forKey: .displayName)
        id = try container.decodeIfPresent(String.self, forKey: .id)
            ?? WorkspaceEngine.targetKey(hostDeviceId: hostDeviceId, appId: appId)
        mode = try container.decodeIfPresent(String.self, forKey: .mode) ?? "app"
        hostName = try container.decodeIfPresent(String.self, forKey: .hostName)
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

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        workspaceId = try container.decode(String.self, forKey: .workspaceId)
        name = try container.decode(String.self, forKey: .name)
        targets = try container.decodeIfPresent([WorkspaceTarget].self, forKey: .targets) ?? []
        suppressIncompleteWarning = try container.decodeIfPresent(Bool.self, forKey: .suppressIncompleteWarning) ?? false
    }
}

/// Live availability status of a single `WorkspaceTarget` against discovered devices and catalog entries.
public enum WorkspaceTargetAvailability: Equatable, Sendable {
    case available(CatalogAppEntry)
    case hostOffline
    case unavailable

    public var isAvailable: Bool {
        if case .available = self { return true }
        return false
    }

    public var catalogEntry: CatalogAppEntry? {
        if case .available(let entry) = self { return entry }
        return nil
    }
}

/// Pure, testable workspace CRUD, membership, and availability logic.
public enum WorkspaceEngine {
    public static func targetKey(hostDeviceId: String, appId: String) -> String {
        "\(hostDeviceId)::\(appId)"
    }

    public static func contains(appId: String, hostDeviceId: String, in workspace: WorkspaceSummary) -> Bool {
        workspace.targets.contains { $0.hostDeviceId == hostDeviceId && $0.appId == appId }
    }

    public static func workspaces(containing entry: CatalogAppEntry, in workspaces: [WorkspaceSummary]) -> [WorkspaceSummary] {
        workspaces.filter { contains(appId: entry.appId, hostDeviceId: entry.hostDeviceId, in: $0) }
    }

    public static func deduplicatedTargets(_ targets: [WorkspaceTarget]) -> [WorkspaceTarget] {
        var seen: Set<String> = []
        var result: [WorkspaceTarget] = []
        result.reserveCapacity(targets.count)
        for target in targets {
            let key = targetKey(hostDeviceId: target.hostDeviceId, appId: target.appId)
            if seen.insert(key).inserted {
                result.append(target)
            }
        }
        return result
    }

    @discardableResult
    public static func createWorkspace(
        name: String,
        targets: [WorkspaceTarget],
        workspaceId: String = UUID().uuidString,
        in workspaces: inout [WorkspaceSummary]
    ) -> WorkspaceSummary? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let uniqueTargets = deduplicatedTargets(targets)
        guard !trimmed.isEmpty, !uniqueTargets.isEmpty else { return nil }
        let created = WorkspaceSummary(workspaceId: workspaceId, name: trimmed, targets: uniqueTargets)
        workspaces.append(created)
        return created
    }

    @discardableResult
    public static func updateWorkspace(
        id: String,
        name: String,
        targets: [WorkspaceTarget],
        in workspaces: inout [WorkspaceSummary]
    ) -> WorkspaceSummary? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let uniqueTargets = deduplicatedTargets(targets)
        guard !trimmed.isEmpty, !uniqueTargets.isEmpty else { return nil }
        guard let idx = workspaces.firstIndex(where: { $0.workspaceId == id }) else { return nil }
        workspaces[idx].name = trimmed
        workspaces[idx].targets = uniqueTargets
        return workspaces[idx]
    }

    @discardableResult
    public static func deleteWorkspace(id: String, in workspaces: inout [WorkspaceSummary]) -> Bool {
        let before = workspaces.count
        workspaces.removeAll { $0.workspaceId == id }
        return workspaces.count != before
    }

    /// Toggles membership of `entry` inside the workspace matching `workspaceId`.
    /// Returns `true` if the app is now a member, `false` if removed (or workspace not found).
    @discardableResult
    public static func toggleApp(
        _ entry: CatalogAppEntry,
        inWorkspaceId workspaceId: String,
        workspaces: inout [WorkspaceSummary]
    ) -> Bool {
        guard let idx = workspaces.firstIndex(where: { $0.workspaceId == workspaceId }) else {
            return false
        }
        if let targetIdx = workspaces[idx].targets.firstIndex(where: {
            $0.hostDeviceId == entry.hostDeviceId && $0.appId == entry.appId
        }) {
            workspaces[idx].targets.remove(at: targetIdx)
            return false
        } else {
            workspaces[idx].targets.append(WorkspaceTarget(entry: entry))
            return true
        }
    }

    public static func targetAvailability(
        _ target: WorkspaceTarget,
        devices: [DeviceEntry],
        catalogApps: [CatalogAppEntry]
    ) -> WorkspaceTargetAvailability {
        let device = devices.first(where: { $0.deviceId == target.hostDeviceId })
        if let device, !device.online {
            return .hostOffline
        }
        if let entry = catalogApps.first(where: {
            $0.hostDeviceId == target.hostDeviceId && $0.appId == target.appId && $0.isAccessible
        }) {
            return .available(entry)
        }
        return .unavailable
    }

    public static func evaluateTargets(
        of workspace: WorkspaceSummary,
        devices: [DeviceEntry],
        catalogApps: [CatalogAppEntry]
    ) -> [(target: WorkspaceTarget, availability: WorkspaceTargetAvailability)] {
        workspace.targets.map { target in
            (target: target, availability: targetAvailability(target, devices: devices, catalogApps: catalogApps))
        }
    }

    public static func hasUnavailableTargets(
        in workspace: WorkspaceSummary,
        devices: [DeviceEntry],
        catalogApps: [CatalogAppEntry]
    ) -> Bool {
        workspace.targets.contains {
            !targetAvailability($0, devices: devices, catalogApps: catalogApps).isAvailable
        }
    }

    public static func resolvedHostName(
        for target: WorkspaceTarget,
        devices: [DeviceEntry],
        catalogApps: [CatalogAppEntry]
    ) -> String {
        if let device = devices.first(where: { $0.deviceId == target.hostDeviceId }),
           !device.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        {
            return device.name
        }
        if let entry = catalogApps.first(where: { $0.hostDeviceId == target.hostDeviceId }),
           !entry.hostName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        {
            return entry.hostName
        }
        if let stored = target.hostName?.trimmingCharacters(in: .whitespacesAndNewlines), !stored.isEmpty {
            return stored
        }
        return target.hostDeviceId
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
