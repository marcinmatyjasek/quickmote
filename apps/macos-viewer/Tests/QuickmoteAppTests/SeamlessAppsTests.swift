import XCTest
@testable import QuickmoteAppCore

final class SeamlessAppsTests: XCTestCase {
    // MARK: - Catalog Engine (500+ entries, search, filtering, pinning, reordering, hiding, revoked exclusion)

    func testCatalogFilterEngineHandles500EntriesAndNeverReturnsInaccessibleOrRevoked() {
        var entries: [CatalogAppEntry] = []
        entries.reserveCapacity(520)

        for i in 0..<500 {
            let hostIndex = i % 5
            let os = hostIndex == 0 ? "macos" : (hostIndex % 2 == 0 ? "windows" : "linux")
            entries.append(
                CatalogAppEntry(
                    appId: "app-\(i)",
                    name: "Tool \(i) Suite",
                    hostDeviceId: "host-\(hostIndex)",
                    hostName: "Workstation \(hostIndex)",
                    osKind: os,
                    pinned: i < 5,
                    running: i % 10 == 0,
                    recent: i % 7 == 0,
                    hidden: i == 3,
                    manual: i % 25 == 0,
                    groupIds: ["grp-\(i % 4)"],
                    launchPolicy: "allowed"
                )
            )
        }

        // Add revoked / inaccessible / denied entries that must NEVER leak into results
        entries.append(
            CatalogAppEntry(
                appId: "app-revoked",
                name: "Secret Revoked App",
                hostDeviceId: "host-0",
                hostName: "Workstation 0",
                osKind: "macos",
                pinned: true,
                running: true,
                recent: true,
                hidden: false,
                manual: false,
                groupIds: ["grp-0"],
                launchPolicy: "revoked"
            )
        )
        entries.append(
            CatalogAppEntry(
                appId: "app-inaccessible",
                name: "Inaccessible App",
                hostDeviceId: "host-1",
                hostName: "Workstation 1",
                osKind: "linux",
                pinned: true,
                running: true,
                recent: true,
                hidden: false,
                manual: false,
                groupIds: ["grp-0"],
                launchPolicy: "inaccessible"
            )
        )

        // Default view prefers `.pinned` once pinned accessible entries exist
        XCTAssertEqual(CatalogFilterEngine.recommendedInitialView(for: entries), .pinned)

        // All query excludes hidden (app-3) and both revoked/inaccessible entries -> 499 items
        let allResults = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .all))
        XCTAssertEqual(allResults.count, 499)
        XCTAssertFalse(allResults.contains(where: { $0.appId == "app-revoked" }))
        XCTAssertFalse(allResults.contains(where: { $0.appId == "app-inaccessible" }))
        XCTAssertFalse(allResults.contains(where: { $0.appId == "app-3" }))

        // Pinned query returns 4 accessible non-hidden pinned entries (0, 1, 2, 4)
        let pinnedResults = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .pinned))
        XCTAssertEqual(pinnedResults.map(\.appId), ["app-0", "app-1", "app-2", "app-4"])

        // Running query excludes revoked/inaccessible
        let runningResults = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .running))
        XCTAssertEqual(runningResults.count, 50)
        XCTAssertTrue(runningResults.allSatisfy(\.running))

        // Search + host + group + OS filter
        let filtered = CatalogFilterEngine.filter(
            entries,
            query: CatalogQuery(
                view: .all,
                searchText: "tool 40",
                hostDeviceId: "host-0",
                groupId: "grp-0",
                osKind: "macos"
            )
        )
        XCTAssertTrue(filtered.contains(where: { $0.appId == "app-40" }))
        XCTAssertTrue(filtered.allSatisfy { $0.hostDeviceId == "host-0" && $0.osKind == "macos" && $0.groupIds.contains("grp-0") })

        // Pinning, reordering, and hiding mutations
        CatalogFilterEngine.togglePin(appId: "app-10", hostDeviceId: "host-0", in: &entries)
        var updatedPinned = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .pinned))
        XCTAssertTrue(updatedPinned.contains(where: { $0.appId == "app-10" }))

        CatalogFilterEngine.reorderPinned(appId: "app-10", hostDeviceId: "host-0", toIndex: 0, in: &entries)
        updatedPinned = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .pinned))
        XCTAssertEqual(updatedPinned.first?.appId, "app-10")

        CatalogFilterEngine.setHidden(true, appId: "app-10", hostDeviceId: "host-0", in: &entries)
        updatedPinned = CatalogFilterEngine.filter(entries, query: CatalogQuery(view: .pinned))
        XCTAssertFalse(updatedPinned.contains(where: { $0.appId == "app-10" }))
    }

    func testRecommendedInitialViewFallsBackWhenNoPinnedAppsExist() {
        let unpinned = [
            CatalogAppEntry(
                appId: "code",
                name: "VS Code",
                hostDeviceId: "host-1",
                hostName: "Linux Box",
                osKind: "linux",
                pinned: false,
                running: true,
                recent: false,
                hidden: false,
                manual: false,
                groupIds: [],
                launchPolicy: "allowed"
            ),
        ]
        XCTAssertEqual(CatalogFilterEngine.recommendedInitialView(for: unpinned), .running)

        let idle = [
            CatalogAppEntry(
                appId: "code",
                name: "VS Code",
                hostDeviceId: "host-1",
                hostName: "Linux Box",
                osKind: "linux",
                pinned: false,
                running: false,
                recent: false,
                hidden: false,
                manual: false,
                groupIds: [],
                launchPolicy: "allowed"
            ),
        ]
        XCTAssertEqual(CatalogFilterEngine.recommendedInitialView(for: idle), .all)
    }

    // MARK: - 6 Guided Permission Presets & Missing Grants

    func testAllSixPermissionPresetsHaveDistinctEnAndPlCopyAndMissingGrantsCalculation() {
        XCTAssertEqual(PermissionPresetChoice.allCases.count, 6)
        XCTAssertEqual(
            Set(PermissionPresetChoice.allCases),
            Set([.myDevices, .desktopOnly, .appsOnly, .selectedApps, .viewOnly, .custom])
        )

        for preset in PermissionPresetChoice.allCases {
            let enTitle = preset.title(for: .en)
            let plTitle = preset.title(for: .pl)
            let enDesc = preset.description(for: .en)
            let plDesc = preset.description(for: .pl)

            XCTAssertFalse(enTitle.isEmpty)
            XCTAssertFalse(plTitle.isEmpty)
            XCTAssertFalse(enDesc.isEmpty)
            XCTAssertFalse(plDesc.isEmpty)
            XCTAssertNotEqual(enTitle, plTitle, "Preset \(preset) title must be localized in EN and PL")
            XCTAssertNotEqual(enDesc, plDesc, "Preset \(preset) description must be localized in EN and PL")
        }

        // Missing grants only reports what isn't already granted
        let existing: Set<String> = ["view", "desktop"]
        let missingForMyDevices = PermissionPresetChoice.myDevices.missingGrants(given: existing)
        XCTAssertFalse(missingForMyDevices.contains("view"))
        XCTAssertFalse(missingForMyDevices.contains("desktop"))
        XCTAssertTrue(missingForMyDevices.contains("control"))
        XCTAssertTrue(missingForMyDevices.contains("apps"))

        XCTAssertTrue(PermissionPresetChoice.viewOnly.missingGrants(given: ["view"]).isEmpty)
    }

    // MARK: - Host Capability Notices (Older Peer, Missing Permission, macOS 13 Apps Gating, Offline, Limited)

    func testHostCapabilityNoticeDistinguishesAllRequiredStates() {
        let offlineDevice = DeviceEntry(
            deviceId: "d1", name: "Studio", address: "192.0.2.1:4433",
            paired: true, favorite: false, online: false,
            connectionType: "direct", permissions: "view,control,clipboard",
            canConnect: false, canWake: false
        )
        XCTAssertEqual(HostCapabilityNotice.evaluate(device: offlineDevice, capabilities: nil), .offline)

        let onlineDevice = DeviceEntry(
            deviceId: "d2", name: "MacBook", address: "192.0.2.2:4433",
            paired: true, favorite: true, online: true,
            connectionType: "direct", permissions: "view,control,clipboard",
            canConnect: true, canWake: false
        )

        let macOs13Caps = HostCapabilitiesSummary(
            desktopSupported: true,
            appsSupported: false,
            protocolVersion: 2,
            independentSessionsLimited: false,
            macOsAppsHostSupported: false,
            osKind: "macos",
            osVersion: "13.6",
            missingPermissions: []
        )
        XCTAssertEqual(
            HostCapabilityNotice.evaluate(device: onlineDevice, capabilities: macOs13Caps),
            .macOs13AppsHostUnsupported(osVersion: "13.6")
        )

        let olderPeerCaps = HostCapabilitiesSummary(
            desktopSupported: true,
            appsSupported: false,
            protocolVersion: 1,
            independentSessionsLimited: false,
            macOsAppsHostSupported: true,
            osKind: "linux",
            osVersion: "6.8",
            missingPermissions: []
        )
        XCTAssertEqual(HostCapabilityNotice.evaluate(device: onlineDevice, capabilities: olderPeerCaps), .olderPeer)

        let missingPermCaps = HostCapabilitiesSummary(
            desktopSupported: true,
            appsSupported: true,
            protocolVersion: 2,
            independentSessionsLimited: false,
            macOsAppsHostSupported: true,
            osKind: "linux",
            osVersion: "6.8",
            missingPermissions: ["apps.launch"]
        )
        XCTAssertEqual(
            HostCapabilityNotice.evaluate(device: onlineDevice, capabilities: missingPermCaps),
            .missingPermission(missing: ["apps.launch"])
        )

        let limitedCaps = HostCapabilitiesSummary(
            desktopSupported: true,
            appsSupported: true,
            protocolVersion: 2,
            independentSessionsLimited: true,
            macOsAppsHostSupported: true,
            osKind: "windows",
            osVersion: "11",
            missingPermissions: []
        )
        XCTAssertEqual(
            HostCapabilityNotice.evaluate(device: onlineDevice, capabilities: limitedCaps),
            .independentSessionsLimited
        )

        let fullCaps = HostCapabilitiesSummary(
            desktopSupported: true,
            appsSupported: true,
            protocolVersion: 2,
            independentSessionsLimited: false,
            macOsAppsHostSupported: true,
            osKind: "macos",
            osVersion: "14.5",
            missingPermissions: []
        )
        XCTAssertNil(HostCapabilityNotice.evaluate(device: onlineDevice, capabilities: fullCaps))
    }

    // MARK: - Backward-Compatible AppSettings Decoding (v0.1.5 JSON)

    func testAppSettingsV015JsonDecodesWithSeamlessAppsDefaults() throws {
        let v015Json = """
        {
          "language": "en",
          "hostPort": 4433,
          "cursorMode": "local",
          "inputMode": "auto-translate",
          "captureGestures": true,
          "shareAtLogin": false,
          "portableMode": false,
          "rememberPairing": false,
          "allowLoopback": false,
          "hostFps": 60,
          "reconnectWindowSecs": 120,
          "qualityProfile": "auto",
          "resolutionScale": "auto",
          "maxBitrateKbps": null
        }
        """
        let decoded = try JSONDecoder().decode(AppSettings.self, from: Data(v015Json.utf8))
        XCTAssertEqual(decoded.defaultDeviceAction, .desktop)
        XCTAssertEqual(decoded.startupTab, .devices)
        XCTAssertFalse(decoded.enableCornerDwell)
        XCTAssertEqual(decoded.preferredScaleMode, .fit)
        XCTAssertFalse(decoded.gameModeEnabled)

        // Round-trip customized values
        var updated = decoded
        updated.defaultDeviceAction = .apps
        updated.startupTab = .apps
        updated.enableCornerDwell = true
        updated.preferredScaleMode = .native
        updated.gameModeEnabled = true

        let encoded = try JSONEncoder().encode(updated)
        let roundTripped = try JSONDecoder().decode(AppSettings.self, from: encoded)
        XCTAssertEqual(roundTripped, updated)
    }

    // MARK: - Command+Q Remote Window Safety Policy

    func testCommandQClosesOnlyFocusedRemoteWindowEvenWhenCaptureInactiveOrViewOnly() {
        // Remote viewer window with capture active -> close focused window only, never quit app
        XCTAssertEqual(
            CommandQPolicy.decide(isKeyWindowRemoteViewer: true, inputCaptureActive: true, viewOnly: false),
            .closeFocusedRemoteWindow
        )
        // Remote viewer window with capture released -> STILL close focused window only!
        XCTAssertEqual(
            CommandQPolicy.decide(isKeyWindowRemoteViewer: true, inputCaptureActive: false, viewOnly: false),
            .closeFocusedRemoteWindow
        )
        // Remote viewer window in view-only mode -> STILL close focused window only!
        XCTAssertEqual(
            CommandQPolicy.decide(isKeyWindowRemoteViewer: true, inputCaptureActive: false, viewOnly: true),
            .closeFocusedRemoteWindow
        )
        // Manager window (not a remote viewer window) -> normal Quit allowed
        XCTAssertEqual(
            CommandQPolicy.decide(isKeyWindowRemoteViewer: false, inputCaptureActive: false, viewOnly: false),
            .terminateApplication
        )
    }

    // MARK: - Seamless Apps CLI Builders

    func testSeamlessAppsCliCommandBuildersProduceExpectedArguments() {
        XCTAssertEqual(
            CliCommandBuilder.appsCatalog(target: "qm-dev-1"),
            ["apps", "catalog", "qm-dev-1", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsLaunch(target: "qm-dev-1", appId: "org.mozilla.firefox", allowLoopback: true),
            ["apps", "launch", "qm-dev-1", "--app", "org.mozilla.firefox", "--allow-loopback", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsWindows(target: "qm-dev-1"),
            ["apps", "windows", "qm-dev-1", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.accessSetPreset(
                deviceId: "qm-dev-1",
                preset: .selectedApps,
                allowedAppIds: ["code", "firefox"]
            ),
            ["access", "--device", "qm-dev-1", "--preset", "selected-apps", "--allow-app", "code", "--allow-app", "firefox", "--json"]
        )
    }

    // MARK: - EN & PL Localization Completeness for All New Strings

    func testSeamlessAppsLocalizationStringsAreNonEmptyAndDistinctInEnAndPl() {
        let en = AppStrings.forLanguage(.en)
        let pl = AppStrings.forLanguage(.pl)

        let pairs: [(String, String, String)] = [
            ("tabApps", en.tabApps, pl.tabApps),
            ("tabWorkspaces", en.tabWorkspaces, pl.tabWorkspaces),
            ("desktopAction", en.desktopAction, pl.desktopAction),
            ("appsAction", en.appsAction, pl.appsAction),
            ("detailsAction", en.detailsAction, pl.detailsAction),
            ("catalogPinned", en.catalogPinned, pl.catalogPinned),
            ("catalogRunning", en.catalogRunning, pl.catalogRunning),
            ("catalogRecent", en.catalogRecent, pl.catalogRecent),
            ("catalogAll", en.catalogAll, pl.catalogAll),
            ("catalogListLayout", en.catalogListLayout, pl.catalogListLayout),
            ("catalogGridLayout", en.catalogGridLayout, pl.catalogGridLayout),
            ("catalogSearchPlaceholder", en.catalogSearchPlaceholder, pl.catalogSearchPlaceholder),
            ("catalogAllHosts", en.catalogAllHosts, pl.catalogAllHosts),
            ("catalogAllOs", en.catalogAllOs, pl.catalogAllOs),
            ("catalogPin", en.catalogPin, pl.catalogPin),
            ("catalogUnpin", en.catalogUnpin, pl.catalogUnpin),
            ("catalogHide", en.catalogHide, pl.catalogHide),
            ("catalogLaunch", en.catalogLaunch, pl.catalogLaunch),
            ("catalogEmptyTitle", en.catalogEmptyTitle, pl.catalogEmptyTitle),
            ("catalogEmptySubtitle", en.catalogEmptySubtitle, pl.catalogEmptySubtitle),
            ("catalogChooseAppPrompt", en.catalogChooseAppPrompt, pl.catalogChooseAppPrompt),
            ("workspacesEmptyTitle", en.workspacesEmptyTitle, pl.workspacesEmptyTitle),
            ("workspacesEmptySubtitle", en.workspacesEmptySubtitle, pl.workspacesEmptySubtitle),
            ("workspaceLaunchAll", en.workspaceLaunchAll, pl.workspaceLaunchAll),
            ("permissionPresetLabel", en.permissionPresetLabel, pl.permissionPresetLabel),
            ("missingGrantsHeader", en.missingGrantsHeader, pl.missingGrantsHeader),
            ("allGrantsSatisfied", en.allGrantsSatisfied, pl.allGrantsSatisfied),
            ("noticeOlderPeerTitle", en.noticeOlderPeerTitle, pl.noticeOlderPeerTitle),
            ("noticeOlderPeerDesc", en.noticeOlderPeerDesc, pl.noticeOlderPeerDesc),
            ("noticeMissingPermissionTitle", en.noticeMissingPermissionTitle, pl.noticeMissingPermissionTitle),
            ("noticeMissingPermissionDesc", en.noticeMissingPermissionDesc, pl.noticeMissingPermissionDesc),
            ("noticeMacOs13AppsTitle", en.noticeMacOs13AppsTitle, pl.noticeMacOs13AppsTitle),
            ("noticeMacOs13AppsDesc", en.noticeMacOs13AppsDesc, pl.noticeMacOs13AppsDesc),
            ("noticeOfflineTitle", en.noticeOfflineTitle, pl.noticeOfflineTitle),
            ("noticeOfflineDesc", en.noticeOfflineDesc, pl.noticeOfflineDesc),
            ("noticeLimitedSessionsTitle", en.noticeLimitedSessionsTitle, pl.noticeLimitedSessionsTitle),
            ("noticeLimitedSessionsDesc", en.noticeLimitedSessionsDesc, pl.noticeLimitedSessionsDesc),
            ("menuPinnedAppsHeader", en.menuPinnedAppsHeader, pl.menuPinnedAppsHeader),
            ("menuNoPinnedApps", en.menuNoPinnedApps, pl.menuNoPinnedApps),
            ("defaultDeviceActionLabel", en.defaultDeviceActionLabel, pl.defaultDeviceActionLabel),
            ("startupTabLabel", en.startupTabLabel, pl.startupTabLabel),
            ("cornerDwellLabel", en.cornerDwellLabel, pl.cornerDwellLabel),
            ("preferredScaleModeLabel", en.preferredScaleModeLabel, pl.preferredScaleModeLabel),
            ("gameModeLabel", en.gameModeLabel, pl.gameModeLabel),
        ]

        for (key, enVal, plVal) in pairs {
            XCTAssertFalse(enVal.isEmpty, "EN string \(key) must be non-empty")
            XCTAssertFalse(plVal.isEmpty, "PL string \(key) must be non-empty")
            XCTAssertNotEqual(enVal, plVal, "EN and PL strings for \(key) must be distinct")
        }
    }
}
