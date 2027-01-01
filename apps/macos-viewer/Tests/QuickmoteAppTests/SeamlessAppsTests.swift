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
        XCTAssertEqual(decoded.workspaces, [])

        // Round-trip customized values including persisted workspaces
        var updated = decoded
        updated.defaultDeviceAction = .apps
        updated.startupTab = .apps
        updated.enableCornerDwell = true
        updated.preferredScaleMode = .native
        updated.gameModeEnabled = true
        updated.workspaces = [
            WorkspaceSummary(
                workspaceId: "ws-coding",
                name: "Coding",
                targets: [
                    WorkspaceTarget(
                        id: "host-1::dev.zed.Zed",
                        hostDeviceId: "host-1",
                        appId: "dev.zed.Zed",
                        displayName: "Zed",
                        mode: "app",
                        hostName: "work-linux"
                    ),
                    WorkspaceTarget(
                        id: "host-1::org.mozilla.firefox",
                        hostDeviceId: "host-1",
                        appId: "org.mozilla.firefox",
                        displayName: "Firefox",
                        mode: "app",
                        hostName: "work-linux"
                    ),
                ]
            ),
        ]

        let encoded = try JSONEncoder().encode(updated)
        let roundTripped = try JSONDecoder().decode(AppSettings.self, from: encoded)
        XCTAssertEqual(roundTripped, updated)
        XCTAssertEqual(roundTripped.workspaces.count, 1)
        XCTAssertEqual(roundTripped.workspaces[0].name, "Coding")
        XCTAssertEqual(roundTripped.workspaces[0].targets.map(\.displayName), ["Zed", "Firefox"])
        XCTAssertEqual(roundTripped.workspaces[0].targets.first?.hostName, "work-linux")
    }

    func testLegacyWorkspaceTargetWithoutHostNameDecodesCleanly() throws {
        let legacyWorkspaceJson = """
        {
          "workspace_id": "ws-legacy",
          "name": "Daily",
          "targets": [
            {
              "id": "t-1",
              "hostDeviceId": "dev-1",
              "appId": "org.mozilla.firefox",
              "displayName": "Firefox",
              "mode": "app"
            }
          ]
        }
        """
        let decoded = try JSONDecoder().decode(WorkspaceSummary.self, from: Data(legacyWorkspaceJson.utf8))
        XCTAssertEqual(decoded.workspaceId, "ws-legacy")
        XCTAssertEqual(decoded.name, "Daily")
        XCTAssertFalse(decoded.suppressIncompleteWarning)
        XCTAssertEqual(decoded.targets.count, 1)
        XCTAssertNil(decoded.targets[0].hostName)
    }

    // MARK: - AppBadgeStyle Category Symbol & Monogram Resolution

    func testAppBadgeStyleResolvesCategorySymbolsAndDeterministicMonograms() {
        // Browsers -> globe
        for (name, appId) in [
            ("Firefox", "org.mozilla.firefox"),
            ("Zen Browser", "app.zen_browser.zen"),
            ("Google Chrome", "com.google.Chrome"),
            ("Chromium", "org.chromium.Chromium"),
            ("Helium", "net.imput.helium"),
            ("Safari", "com.apple.Safari"),
            ("Microsoft Edge", "com.microsoft.Edge"),
            ("Brave Browser", "com.brave.Browser"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "globe", "Expected globe for \(name) (\(appId))")
            XCTAssertEqual(style.tint, .blue)
        }

        // Terminals -> terminal
        for (name, appId) in [
            ("Terminal", "com.apple.Terminal"),
            ("Ptyxis", "org.gnome.Ptyxis"),
            ("Kitty", "net.kovidgoyal.kitty"),
            ("Alacritty", "org.alacritty"),
            ("Warp", "dev.warp.Warp-Stable"),
            ("iTerm2", "com.googlecode.iterm2"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "terminal", "Expected terminal for \(name) (\(appId))")
            XCTAssertEqual(style.tint, .slate)
        }

        // Code editors & IDEs -> chevron.left.forwardslash.chevron.right
        for (name, appId) in [
            ("Zed", "dev.zed.Zed"),
            ("Code", "com.visualstudio.code"),
            ("Visual Studio Code", "code.desktop"),
            ("VS Code", "vscode"),
            ("Xcode", "com.apple.dt.Xcode"),
            ("Cursor", "com.todesktop.cursor"),
            ("Sublime Text", "com.sublimetext.4"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(
                style.symbolName,
                "chevron.left.forwardslash.chevron.right",
                "Expected code symbol for \(name) (\(appId))"
            )
            XCTAssertEqual(style.tint, .indigo)
        }

        // App stores -> bag
        for (name, appId) in [
            ("App Center", "snap-store"),
            ("Bazaar", "io.github.kolunmi.Bazaar"),
            ("App Store", "com.apple.AppStore"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "bag", "Expected bag for \(name) (\(appId))")
            XCTAssertEqual(style.tint, .teal)
        }

        // File managers -> folder
        for (name, appId) in [
            ("Files", "org.gnome.Nautilus"),
            ("Pliki", "org.gnome.Nautilus"),
            ("Finder", "com.apple.finder"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "folder", "Expected folder for \(name) (\(appId))")
            XCTAssertEqual(style.tint, .blue)
        }

        // Calculator -> plus.forwardslash.minus
        XCTAssertEqual(
            AppBadgeStyle.resolve(name: "Calculator", appId: "org.gnome.Calculator").symbolName,
            "plus.forwardslash.minus"
        )
        XCTAssertEqual(
            AppBadgeStyle.resolve(name: "Kalkulator", appId: "com.apple.calculator").symbolName,
            "plus.forwardslash.minus"
        )

        // Clocks -> clock
        XCTAssertEqual(AppBadgeStyle.resolve(name: "Clocks", appId: "org.gnome.clocks").symbolName, "clock")

        // Settings / Network -> gearshape
        XCTAssertEqual(AppBadgeStyle.resolve(name: "Settings", appId: "org.gnome.Settings").symbolName, "gearshape")
        XCTAssertEqual(AppBadgeStyle.resolve(name: "Network", appId: "nm-connection-editor").symbolName, "gearshape")

        // Messaging / AI -> message
        for (name, appId) in [
            ("Slack", "com.tinyspeck.slackmacgap"),
            ("Discord", "com.discordapp.Discord"),
            ("Messages", "com.apple.MobileSMS"),
            ("Claude", "com.anthropic.claude"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "message", "Expected message for \(name)")
            XCTAssertEqual(style.tint, .purple)
        }

        // Notes / Text / Obsidian -> doc.text
        for (name, appId) in [
            ("Notes", "com.apple.Notes"),
            ("Text Editor", "org.gnome.TextEditor"),
            ("Obsidian", "md.obsidian"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "doc.text", "Expected doc.text for \(name)")
            XCTAssertEqual(style.tint, .green)
        }

        // Disk / Monitor -> chart.pie
        for (name, appId) in [
            ("Disk Usage Analyzer", "org.gnome.baobab"),
            ("System Monitor", "org.gnome.SystemMonitor"),
            ("Disk Utility", "com.apple.DiskUtility"),
        ] {
            let style = AppBadgeStyle.resolve(name: name, appId: appId)
            XCTAssertEqual(style.symbolName, "chart.pie", "Expected chart.pie for \(name)")
            XCTAssertEqual(style.tint, .teal)
        }

        // Substring false-positive resistance + crisp 1-letter monogram fallback
        let unicodeTool = AppBadgeStyle.resolve(name: "Unicode Converter", appId: "org.example.unicode")
        XCTAssertNil(unicodeTool.symbolName)
        XCTAssertEqual(unicodeTool.monogram, "U")

        let restoreTool = AppBadgeStyle.resolve(name: "Restore Wizard", appId: "org.example.restore")
        XCTAssertNil(restoreTool.symbolName)
        XCTAssertEqual(restoreTool.monogram, "R")

        let citizenApp = AppBadgeStyle.resolve(name: "Citizen Portal", appId: "org.example.citizen")
        XCTAssertNil(citizenApp.symbolName)
        XCTAssertEqual(citizenApp.monogram, "C")

        let blenderFirst = AppBadgeStyle.resolve(name: "Blender", appId: "org.blender.Blender")
        let blenderSecond = AppBadgeStyle.resolve(name: "Blender", appId: "org.blender.Blender")
        XCTAssertNil(blenderFirst.symbolName)
        XCTAssertEqual(blenderFirst.monogram, "B")
        XCTAssertEqual(blenderFirst, blenderSecond)

        let blankFallback = AppBadgeStyle.resolve(name: "   ", appId: "---")
        XCTAssertNil(blankFallback.symbolName)
        XCTAssertEqual(blankFallback.monogram, "A")
    }

    // MARK: - WorkspaceEngine CRUD, Membership Toggle & Availability Evaluation

    func testWorkspaceEngineCrudToggleMembershipAndAvailability() {
        let onlineHost = DeviceEntry(
            deviceId: "host-linux",
            name: "Linux Studio",
            address: "192.0.2.10:4433",
            paired: true,
            favorite: true,
            online: true,
            connectionType: "direct",
            permissions: "view,control,clipboard",
            canConnect: true,
            canWake: false
        )
        let offlineHost = DeviceEntry(
            deviceId: "host-mac",
            name: "Studio Mac",
            address: "192.0.2.11:4433",
            paired: true,
            favorite: false,
            online: false,
            connectionType: "direct",
            permissions: "view,control,clipboard",
            canConnect: false,
            canWake: false
        )

        let zed = CatalogAppEntry(
            appId: "dev.zed.Zed",
            name: "Zed",
            hostDeviceId: "host-linux",
            hostName: "Linux Studio",
            osKind: "linux",
            running: true
        )
        let firefox = CatalogAppEntry(
            appId: "org.mozilla.firefox",
            name: "Firefox",
            hostDeviceId: "host-linux",
            hostName: "Linux Studio",
            osKind: "linux",
            running: false
        )
        let revokedApp = CatalogAppEntry(
            appId: "com.secret.app",
            name: "Revoked Tool",
            hostDeviceId: "host-linux",
            hostName: "Linux Studio",
            osKind: "linux",
            launchPolicy: "revoked"
        )
        let safariTarget = WorkspaceTarget(
            hostDeviceId: "host-mac",
            appId: "com.apple.Safari",
            displayName: "Safari",
            hostName: "Studio Mac"
        )

        var workspaces: [WorkspaceSummary] = []

        // Validation: blank name or empty targets rejected
        XCTAssertNil(WorkspaceEngine.createWorkspace(name: "   ", targets: [WorkspaceTarget(entry: zed)], in: &workspaces))
        XCTAssertNil(WorkspaceEngine.createWorkspace(name: "Empty", targets: [], in: &workspaces))
        XCTAssertTrue(workspaces.isEmpty)

        // Create with trimming and deduplication
        let created = WorkspaceEngine.createWorkspace(
            name: "  Coding  ",
            targets: [WorkspaceTarget(entry: zed), WorkspaceTarget(entry: zed), safariTarget],
            workspaceId: "ws-1",
            in: &workspaces
        )
        XCTAssertEqual(created?.workspaceId, "ws-1")
        XCTAssertEqual(created?.name, "Coding")
        XCTAssertEqual(created?.targets.count, 2)

        // Membership lookup & toggleApp
        XCTAssertEqual(WorkspaceEngine.workspaces(containing: zed, in: workspaces).map(\.workspaceId), ["ws-1"])
        XCTAssertTrue(WorkspaceEngine.workspaces(containing: firefox, in: workspaces).isEmpty)

        XCTAssertTrue(WorkspaceEngine.toggleApp(firefox, inWorkspaceId: "ws-1", workspaces: &workspaces))
        XCTAssertEqual(WorkspaceEngine.workspaces(containing: firefox, in: workspaces).map(\.workspaceId), ["ws-1"])
        XCTAssertEqual(workspaces[0].targets.count, 3)

        XCTAssertFalse(WorkspaceEngine.toggleApp(firefox, inWorkspaceId: "ws-1", workspaces: &workspaces))
        XCTAssertTrue(WorkspaceEngine.workspaces(containing: firefox, in: workspaces).isEmpty)
        XCTAssertEqual(workspaces[0].targets.count, 2)

        // Update preserves workspaceId
        let updated = WorkspaceEngine.updateWorkspace(
            id: "ws-1",
            name: "Deep Work",
            targets: [WorkspaceTarget(entry: zed), safariTarget, WorkspaceTarget(entry: revokedApp)],
            in: &workspaces
        )
        XCTAssertEqual(updated?.workspaceId, "ws-1")
        XCTAssertEqual(updated?.name, "Deep Work")
        XCTAssertEqual(updated?.targets.count, 3)

        // Availability evaluation distinguishes available, offline host, and unavailable/revoked
        let evaluated = WorkspaceEngine.evaluateTargets(
            of: workspaces[0],
            devices: [onlineHost, offlineHost],
            catalogApps: [zed, firefox, revokedApp]
        )
        XCTAssertEqual(evaluated.count, 3)
        XCTAssertEqual(evaluated[0].availability, .available(zed))
        XCTAssertEqual(evaluated[1].availability, .hostOffline)
        XCTAssertEqual(evaluated[2].availability, .unavailable)
        XCTAssertTrue(
            WorkspaceEngine.hasUnavailableTargets(
                in: workspaces[0],
                devices: [onlineHost, offlineHost],
                catalogApps: [zed, firefox, revokedApp]
            )
        )

        // Resolved host name falls back gracefully when device is missing
        XCTAssertEqual(
            WorkspaceEngine.resolvedHostName(for: safariTarget, devices: [], catalogApps: []),
            "Studio Mac"
        )
        XCTAssertEqual(
            WorkspaceEngine.resolvedHostName(
                for: WorkspaceTarget(hostDeviceId: "dev-unknown", appId: "x", displayName: "X"),
                devices: [],
                catalogApps: []
            ),
            "dev-unknown"
        )

        // Delete
        XCTAssertFalse(WorkspaceEngine.deleteWorkspace(id: "missing-id", in: &workspaces))
        XCTAssertTrue(WorkspaceEngine.deleteWorkspace(id: "ws-1", in: &workspaces))
        XCTAssertTrue(workspaces.isEmpty)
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
            CliCommandBuilder.appsCatalog(target: "qm-dev-1", allowLoopback: true),
            ["apps", "catalog", "qm-dev-1", "--allow-loopback", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsLaunch(target: "qm-dev-1", appId: "org.mozilla.firefox", allowLoopback: true),
            ["apps", "launch", "qm-dev-1", "--app", "org.mozilla.firefox", "--allow-loopback", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsLaunch(
                target: "qm-dev-1",
                appId: "org.mozilla.firefox",
                render: "stdio-pipe",
                lang: .pl,
                inputMode: .autoTranslate,
                allowLoopback: true
            ),
            [
                "apps", "launch", "qm-dev-1",
                "--app", "org.mozilla.firefox",
                "--render", "stdio-pipe",
                "--lang", "pl",
                "--input-mode", "auto-translate",
                "--allow-loopback",
            ]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsWindows(target: "qm-dev-1"),
            ["apps", "windows", "qm-dev-1", "--json"]
        )
        XCTAssertEqual(
            CliCommandBuilder.appsWindows(target: "qm-dev-1", allowLoopback: true),
            ["apps", "windows", "qm-dev-1", "--allow-loopback", "--json"]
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

    // MARK: - Remote Catalog JSON Decoding, Capabilities Parsing & Merge

    func testCatalogResponseParserDecodesSnakeCaseJsonAndCapabilities() throws {
        let json = """
        {
          "schema_version": 1,
          "apps": [
            {
              "app_id": "org.mozilla.firefox",
              "name": "Firefox",
              "host_device_id": "qm-linux-1",
              "host_name": "Ubuntu Workstation",
              "os_kind": "linux",
              "pinned": false,
              "running": true,
              "recent": false,
              "hidden": false,
              "manual": false,
              "group_ids": ["browser"],
              "launch_policy": "allowed",
              "pin_order": null
            },
            {
              "app_id": "com.visualstudio.code",
              "name": "VS Code",
              "host_device_id": "",
              "host_name": "",
              "os_kind": "linux"
            }
          ],
          "capabilities": {
            "os_family": "linux-wayland",
            "os_version": "6.8.0",
            "apps_host_supported": true,
            "desktop_host_supported": true,
            "default_session_ownership": "independent",
            "independent_sessions": {"status": "supported"},
            "existing_window_enumerate": {
              "status": "limited",
              "reason_en": "GNOME Wayland physical window enumeration is limited.",
              "reason_pl": "Wykrywanie fizycznych okien na GNOME Wayland jest ograniczone."
            }
          }
        }
        """

        let parsed = try CatalogResponseParser.parse(
            data: Data(json.utf8),
            fallbackHostId: "qm-linux-1",
            fallbackHostName: "Ubuntu Workstation"
        )

        XCTAssertEqual(parsed.apps.count, 2)
        XCTAssertEqual(parsed.apps[0].appId, "org.mozilla.firefox")
        XCTAssertEqual(parsed.apps[0].name, "Firefox")
        XCTAssertEqual(parsed.apps[0].hostDeviceId, "qm-linux-1")
        XCTAssertEqual(parsed.apps[0].hostName, "Ubuntu Workstation")
        XCTAssertEqual(parsed.apps[0].osKind, "linux")
        XCTAssertTrue(parsed.apps[0].running)
        XCTAssertTrue(parsed.apps[0].isAccessible)
        XCTAssertEqual(parsed.apps[0].groupIds, ["browser"])
        XCTAssertNil(parsed.apps[0].pinOrder)

        // Safe defaults & fallback host identity for minimal entry
        XCTAssertEqual(parsed.apps[1].appId, "com.visualstudio.code")
        XCTAssertEqual(parsed.apps[1].hostDeviceId, "qm-linux-1")
        XCTAssertEqual(parsed.apps[1].hostName, "Ubuntu Workstation")
        XCTAssertFalse(parsed.apps[1].pinned)
        XCTAssertFalse(parsed.apps[1].running)
        XCTAssertFalse(parsed.apps[1].hidden)
        XCTAssertTrue(parsed.apps[1].isAccessible)

        let caps = try XCTUnwrap(parsed.capabilities)
        XCTAssertEqual(caps.osKind, "linux")
        XCTAssertEqual(caps.osVersion, "6.8.0")
        XCTAssertTrue(caps.appsHostSupported)
        XCTAssertTrue(caps.appsSupported)
        XCTAssertTrue(caps.desktopSupported)
        XCTAssertTrue(caps.independentSessionsSupported)
        XCTAssertFalse(caps.independentSessionsLimited)
        XCTAssertFalse(caps.existingWindowEnumerateSupported)
    }

    func testCatalogResponseParserReplacesDefaultQuickmoteHostNameWithFallback() throws {
        let json = """
        {
          "schema_version": 1,
          "apps": [
            {
              "app_id": "com.anthropic.claude",
              "name": "Claude",
              "host_device_id": "qm-linux-1",
              "host_name": "quickmote-host",
              "os_kind": "linux"
            },
            {
              "app_id": "org.mozilla.firefox",
              "name": "Firefox",
              "host_device_id": "qm-linux-1",
              "host_name": "Quickmote-Host",
              "os_kind": "linux"
            },
            {
              "app_id": "org.gnome.Terminal",
              "name": "Terminal",
              "host_device_id": "qm-linux-1",
              "host_name": "Custom Linux Name",
              "os_kind": "linux"
            }
          ]
        }
        """

        let parsed = try CatalogResponseParser.parse(
            data: Data(json.utf8),
            fallbackHostId: "qm-linux-1",
            fallbackHostName: "my-linux-host"
        )

        XCTAssertEqual(parsed.apps.count, 3)
        XCTAssertEqual(parsed.apps[0].hostName, "my-linux-host")
        XCTAssertEqual(parsed.apps[1].hostName, "my-linux-host")
        XCTAssertEqual(parsed.apps[2].hostName, "Custom Linux Name")

        // When fallbackHostName is blank, preserve the incoming placeholder rather than clearing it
        let parsedNoFallback = try CatalogResponseParser.parse(
            data: Data(json.utf8),
            fallbackHostId: "qm-linux-1",
            fallbackHostName: "   "
        )
        XCTAssertEqual(parsedNoFallback.apps[0].hostName, "quickmote-host")
    }

    func testMergeRemoteCatalogPreservesLocalPinnedPinOrderAndHiddenState() {
        let existing = [
            CatalogAppEntry(
                appId: "firefox",
                name: "Firefox",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: true,
                running: false,
                hidden: false,
                pinOrder: 2
            ),
            CatalogAppEntry(
                appId: "htop",
                name: "htop",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: false,
                hidden: true
            ),
            CatalogAppEntry(
                appId: "stale-app",
                name: "Removed App",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: true,
                pinOrder: 0
            ),
            CatalogAppEntry(
                appId: "safari",
                name: "Safari",
                hostDeviceId: "host-mac",
                hostName: "Mac Studio",
                osKind: "macos",
                pinned: true,
                pinOrder: 1
            ),
        ]

        let incoming = [
            CatalogAppEntry(
                appId: "firefox",
                name: "Firefox ESR",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: false,
                running: true,
                hidden: false,
                pinOrder: nil
            ),
            CatalogAppEntry(
                appId: "htop",
                name: "htop",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: false,
                hidden: false
            ),
            CatalogAppEntry(
                appId: "code",
                name: "VS Code",
                hostDeviceId: "host-linux",
                hostName: "Ubuntu",
                osKind: "linux",
                pinned: false,
                hidden: false
            ),
        ]

        let merged = CatalogFilterEngine.mergeRemoteCatalog(
            existing: existing,
            incoming: incoming,
            forHostId: "host-linux"
        )

        // Other host entries remain intact
        let macEntry = merged.first { $0.hostDeviceId == "host-mac" && $0.appId == "safari" }
        XCTAssertNotNil(macEntry)
        XCTAssertEqual(macEntry?.pinned, true)
        XCTAssertEqual(macEntry?.pinOrder, 1)

        // Removed app on host-linux is pruned
        XCTAssertFalse(merged.contains { $0.hostDeviceId == "host-linux" && $0.appId == "stale-app" })

        // Preserved pinned + pinOrder while adopting fresh remote metadata (name, running)
        let firefox = merged.first { $0.hostDeviceId == "host-linux" && $0.appId == "firefox" }
        XCTAssertEqual(firefox?.name, "Firefox ESR")
        XCTAssertEqual(firefox?.running, true)
        XCTAssertEqual(firefox?.pinned, true)
        XCTAssertEqual(firefox?.pinOrder, 2)

        // Preserved hidden state
        let htop = merged.first { $0.hostDeviceId == "host-linux" && $0.appId == "htop" }
        XCTAssertEqual(htop?.hidden, true)

        // Newly discovered remote app included
        XCTAssertTrue(merged.contains { $0.hostDeviceId == "host-linux" && $0.appId == "code" })
    }

    func testCatalogNoticeFormatterExplainsPermissionDeniedAndOlderPeerInEnAndPl() {
        for error in [
            "Could not start the isolated Linux app session.",
            "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            "The Linux app executable could not be found on the host. The desktop was not shared.",
            "Could not locate the macOS app window.",
        ] {
            XCTAssertTrue(CatalogNoticeFormatter.format(errorMessage: error, language: .en).contains("desktop was not shared"))
            XCTAssertTrue(CatalogNoticeFormatter.format(errorMessage: error, language: .pl).contains("Pulpit nie został udostępniony"))
        }
        let appExitEn = CatalogNoticeFormatter.format(
            errorMessage: "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            language: .en
        )
        let appExitPl = CatalogNoticeFormatter.format(
            errorMessage: "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            language: .pl
        )
        XCTAssertFalse(appExitEn.contains("Xvfb"))
        XCTAssertFalse(appExitPl.contains("Xvfb"))
        XCTAssertTrue(appExitEn.contains("closed before opening a window"))
        XCTAssertTrue(appExitPl.contains("zamknęła się przed otwarciem okna"))
        let permEn = CatalogNoticeFormatter.format(
            errorMessage: "unauthorized: missing apps capability for peer",
            language: .en
        )
        let permPl = CatalogNoticeFormatter.format(
            errorMessage: "unauthorized: missing apps capability for peer",
            language: .pl
        )
        XCTAssertTrue(permEn.contains("My Devices"))
        XCTAssertTrue(permEn.contains("Apps Only"))
        XCTAssertTrue(permPl.contains("Moje urządzenia"))
        XCTAssertTrue(permPl.contains("Tylko aplikacje"))
        XCTAssertNotEqual(permEn, permPl)

        let oldEn = CatalogNoticeFormatter.format(
            errorMessage: "unsupported protocol version 1",
            language: .en
        )
        let oldPl = CatalogNoticeFormatter.format(
            errorMessage: "unsupported protocol version 1",
            language: .pl
        )
        XCTAssertFalse(oldEn.isEmpty)
        XCTAssertFalse(oldPl.isEmpty)
        XCTAssertNotEqual(oldEn, oldPl)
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
            ("catalogMoreActions", en.catalogMoreActions, pl.catalogMoreActions),
            ("catalogEmptyTitle", en.catalogEmptyTitle, pl.catalogEmptyTitle),
            ("catalogEmptySubtitle", en.catalogEmptySubtitle, pl.catalogEmptySubtitle),
            ("catalogChooseAppPrompt", en.catalogChooseAppPrompt, pl.catalogChooseAppPrompt),
            ("catalogLoadingLabel", en.catalogLoadingLabel, pl.catalogLoadingLabel),
            ("catalogPermissionDeniedNotice", en.catalogPermissionDeniedNotice, pl.catalogPermissionDeniedNotice),
            ("catalogOlderPeerNotice", en.catalogOlderPeerNotice, pl.catalogOlderPeerNotice),
            ("catalogUnreachableNotice", en.catalogUnreachableNotice, pl.catalogUnreachableNotice),
            ("workspacesEmptyTitle", en.workspacesEmptyTitle, pl.workspacesEmptyTitle),
            ("workspacesEmptySubtitle", en.workspacesEmptySubtitle, pl.workspacesEmptySubtitle),
            ("workspaceLaunchAll", en.workspaceLaunchAll, pl.workspaceLaunchAll),
            ("workspaceIncompleteWarning", en.workspaceIncompleteWarning, pl.workspaceIncompleteWarning),
            ("workspaceCreate", en.workspaceCreate, pl.workspaceCreate),
            ("workspaceCreateTitle", en.workspaceCreateTitle, pl.workspaceCreateTitle),
            ("workspaceEdit", en.workspaceEdit, pl.workspaceEdit),
            ("workspaceEditTitle", en.workspaceEditTitle, pl.workspaceEditTitle),
            ("workspaceDelete", en.workspaceDelete, pl.workspaceDelete),
            ("workspaceDeleteConfirmTitle", en.workspaceDeleteConfirmTitle, pl.workspaceDeleteConfirmTitle),
            ("workspaceDeleteConfirmMessage", en.workspaceDeleteConfirmMessage, pl.workspaceDeleteConfirmMessage),
            ("workspaceNameLabel", en.workspaceNameLabel, pl.workspaceNameLabel),
            ("workspaceNamePlaceholder", en.workspaceNamePlaceholder, pl.workspaceNamePlaceholder),
            ("workspaceSelectAppsLabel", en.workspaceSelectAppsLabel, pl.workspaceSelectAppsLabel),
            ("workspaceSelectedCount", en.workspaceSelectedCount, pl.workspaceSelectedCount),
            ("workspaceAddTo", en.workspaceAddTo, pl.workspaceAddTo),
            ("workspaceNewWithApp", en.workspaceNewWithApp, pl.workspaceNewWithApp),
            ("workspaceNoAppsToAdd", en.workspaceNoAppsToAdd, pl.workspaceNoAppsToAdd),
            ("workspaceHostOfflineBadge", en.workspaceHostOfflineBadge, pl.workspaceHostOfflineBadge),
            ("workspaceTargetUnavailableBadge", en.workspaceTargetUnavailableBadge, pl.workspaceTargetUnavailableBadge),
            ("workspaceSave", en.workspaceSave, pl.workspaceSave),
            ("workspaceCancel", en.workspaceCancel, pl.workspaceCancel),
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
