import AppKit
import QuickmoteAppCore
import SwiftUI
import XCTest
@testable import Quickmote

final class DesktopTests: XCTestCase {
    func testLoginFailureOffersLocalizedRecovery() {
        XCTAssertTrue(SetupCopy(.en).loginFailed.contains("Login Items"))
        XCTAssertTrue(SetupCopy(.pl).loginFailed.contains("Ustawienia systemowe"))
    }

    func testMissingEngineOffersPackageRepair() {
        XCTAssertTrue(AppStrings.forLanguage(.en).binaryMissingWarning.contains("Reinstall Quickmote"))
        XCTAssertTrue(AppStrings.forLanguage(.pl).binaryMissingWarning.contains("Zainstaluj Quickmote ponownie"))
    }

    func testDesktopInvitationStartsLocked() {
        let args = CliCommandBuilder.pairGenerate(hostName: "Office", address: "192.0.2.1:4433", requireApproval: true)
        XCTAssertTrue(args.contains("--require-approval"))
    }

    func testNegotiationIsReadyButNotYetConnected() {
        let copy = SetupCopy(.en)
        XCTAssertEqual(copy.negotiated(input: true), "Desktop ready")
        XCTAssertTrue(copy.negotiated(input: false).contains("View only"))
    }

    @MainActor
    func testManualLaunchDoesNotResumeSharing() {
        let event = NSAppleEventDescriptor(eventClass: AEEventClass(kCoreEventClass),
            eventID: AEEventID(kAEOpenApplication), targetDescriptor: nil,
            returnID: AEReturnID(kAutoGenerateReturnID), transactionID: AETransactionID(kAnyTransactionID))
        XCTAssertFalse(QuickmoteAppDelegate.isLoginLaunch(nil))
        XCTAssertFalse(QuickmoteAppDelegate.isLoginLaunch(event))
        event.setParam(NSAppleEventDescriptor(enumCode: OSType(keyAELaunchedAsLogInItem)),
                       forKeyword: AEKeyword(keyAEPropData))
        XCTAssertTrue(QuickmoteAppDelegate.isLoginLaunch(event))
    }

    func testWaitingStatusUsesCurrentLanguage() {
        let progress = WaitingState.retry(14)
        XCTAssertEqual(progress.label(SetupCopy(.pl)), "Wznawianie… 14 s")
        XCTAssertEqual(progress.label(SetupCopy(.en)), "Reconnecting… 14 s")
    }

    func testRetryEventReportsRemainingWindow() {
        XCTAssertEqual(ClientEventParser.retryRemaining(line: "QUICKMOTE_CLIENT_EVENT retry remaining_secs=17"), 17)
        XCTAssertNil(ClientEventParser.retryRemaining(line: "retry remaining_secs=17"))
        XCTAssertNil(ClientEventParser.retryRemaining(line: "QUICKMOTE_CLIENT_EVENT retry remaining_secs=-1"))
    }

    @MainActor
    func testCompactDashboard() async throws {
        _ = NSApplication.shared
        for language in AppLanguage.allCases {
            let store = QuickmoteStore(initialLanguage: language)
            store.devices = [
                DeviceEntry(deviceId: "test", name: String(repeating: "Remote desktop ", count: 10),
                            address: "192.0.2.10:4433", paired: true, favorite: true, online: true,
                            connectionType: "relayed", permissions: "view", canConnect: true, canWake: false)
            ]
            let root = NSHostingView(rootView: MainWindowView(store: store))
            let size = NSSize(width: 860, height: 600)
            let window = NSWindow(contentRect: NSRect(origin: .zero, size: size),
                                  styleMask: [.borderless], backing: .buffered, defer: false)
            window.contentView = root
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.frame.size, size)
            let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
            root.cacheDisplay(in: root.bounds, to: bitmap)
            // Sample inside solid regions, away from glyphs and antialiased edges.
            func pixel(_ x: Int, _ y: Int) throws -> NSColor {
                let scale = bitmap.pixelsWide / Int(size.width)
                return try XCTUnwrap(bitmap.colorAt(x: x * scale, y: y * scale)?.usingColorSpace(.sRGB))
            }
            let sidebar = try pixel(5, 20)
            XCTAssertEqual(try pixel(220, 20), sidebar)
            XCTAssertNotEqual(try pixel(230, 20), sidebar)
            XCTAssertNotEqual(try pixel(20, 100), sidebar) // Selected navigation item
            let screen = try pixel(300, 210)
            XCTAssertGreaterThan(screen.blueComponent - screen.redComponent, 0.25)
            XCTAssertNotEqual(try pixel(680, 210), try pixel(330, 210)) // Connect action and row
        }
    }

    @MainActor
    func testSettingsDropdownsStayNeutralUnderPrimaryTint() async throws {
        _ = NSApplication.shared
        for appearanceName in [NSAppearance.Name.darkAqua, .aqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: appearanceName))
            var selected = CursorMode.embedded
            let view = ZStack {
                Desktop.surface
                DesktopDropdown(
                    title: "Cursor",
                    selection: Binding(get: { selected }, set: { selected = $0 }),
                    options: [
                        (.local, "Local"),
                        (.embedded, "Embedded in video stream"),
                    ]
                )
            }
            .foregroundStyle(Desktop.ink)
            .tint(Desktop.primary)
            .frame(width: 280, height: 60)

            let root = NSHostingView(rootView: view)
            let size = NSSize(width: 280, height: 60)
            let window = NSWindow(contentRect: NSRect(origin: .zero, size: size),
                                  styleMask: [.borderless], backing: .buffered, defer: false)
            window.appearance = appearance
            root.appearance = appearance
            window.contentView = root
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()

            let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
            root.cacheDisplay(in: root.bounds, to: bitmap)

            let scale = bitmap.pixelsWide / Int(size.width)
            func luminance(_ color: NSColor) -> CGFloat {
                0.2126 * color.redComponent + 0.7152 * color.greenComponent + 0.0722 * color.blueComponent
            }

            // Sample across the dropdown pill and verify neutral styling with strong text contrast.
            var maxBlueDelta: CGFloat = 0
            var minLuminance: CGFloat = 1
            var maxLuminance: CGFloat = 0
            for y in stride(from: 18, to: 42, by: 2) {
                for x in stride(from: 40, to: 240, by: 2) {
                    let color = try XCTUnwrap(bitmap.colorAt(x: x * scale, y: y * scale)?.usingColorSpace(.sRGB))
                    maxBlueDelta = max(maxBlueDelta, color.blueComponent - color.redComponent)
                    let lum = luminance(color)
                    minLuminance = min(minLuminance, lum)
                    maxLuminance = max(maxLuminance, lum)
                }
            }
            XCTAssertLessThan(maxBlueDelta, 0.15, "Dropdown should not inherit blue primary tint in \(appearanceName.rawValue)")
            XCTAssertGreaterThan(maxLuminance - minLuminance, 0.45, "Dropdown text should keep strong contrast in \(appearanceName.rawValue)")
        }
    }

    func testDeviceFiltersPreserveLiveSessionsAndSearchFields() {
        let live = DeviceEntry(deviceId: "test", name: "Łódź", address: "192.0.2.1:4433",
                               paired: true, favorite: true, online: false, connectionType: "relayed",
                               permissions: "view", canConnect: true, canWake: false)
        let online = DeviceEntry(deviceId: "online", name: "Laptop", address: nil,
                                 paired: false, favorite: false, online: true, connectionType: "direct",
                                 permissions: nil, canConnect: false, canWake: false)
        func groups(_ query: String, onlyOnline: Bool = false, sessions: Set<String> = []) -> DeviceGroups {
            DeviceGroups(devices: [online, live], query: query, onlineOnly: onlyOnline, sessions: sessions)
        }
        XCTAssertEqual(groups("", onlyOnline: true).favorites, [])
        XCTAssertEqual(groups("", onlyOnline: true).others, [online])
        XCTAssertEqual(groups("", onlyOnline: true, sessions: [live.id]).favorites, [live])
        for needle in [" łÓDŹ ", "TEST", "192.0.2.", "RELAYED", "VIEW"] {
            XCTAssertEqual(groups(needle).favorites, [live])
            XCTAssertEqual(groups(needle).others, [])
        }
        XCTAssertFalse(groups("   ").filtering)
        XCTAssertTrue(groups("", onlyOnline: true).filtering)
        XCTAssertTrue(groups("missing").filtering)
        XCTAssertTrue(groups("missing").favorites.isEmpty && groups("missing").others.isEmpty)
    }
}

extension DesktopTests {
    func testGuestPairingKeepsThePinWithoutStoringTheInvitation() {
        let args = CliCommandBuilder.connect(target: "192.0.2.1:4433", viewerBin: nil,
            language: .en, inputMode: .autoTranslate, portable: true,
            pairOnConnect: true, fingerprint: "expected")
        XCTAssertTrue(args.contains("--portable"))
        XCTAssertTrue(args.contains("--pair-code-stdin"))
        XCTAssertFalse(args.contains("--remember-pairing"))
        XCTAssertTrue(args.contains("expected"))
    }
}

extension DesktopTests {
    @MainActor
    func testSetupOffersOnlyRelevantActions() {
        let store = QuickmoteStore(initialLanguage: .en)
        store.localTailscaleIp = nil
        XCTAssertEqual(store.setup.networkHelp("needs_login"), "Sign in to Tailscale")
        XCTAssertEqual(store.setup.networkHelp("needs_approval"), "Waiting for administrator approval")
        XCTAssertEqual(store.setup.networkHelp("not_installed"), "Install Tailscale")
        XCTAssertTrue(store.needsSetup)
        XCTAssertFalse(store.canInvite)
        store.hostState = .starting
        XCTAssertFalse(store.canInvite)
        store.hostState = .listening(address: "192.0.2.1:4433", fingerprint: "test")
        XCTAssertTrue(store.canInvite)
        XCTAssertEqual(AppLanguage.preferred("pl-PL"), .pl)
        XCTAssertEqual(AppLanguage.preferred("fr-FR"), .en)
    }
}

extension DesktopTests {
    @MainActor
    func testCodePickerOffersOnlyAddressableUnpairedPeers() {
        let store = QuickmoteStore(initialLanguage: .en)
        store.devices = ["Office", "Unreachable", "Saved"].map { name in
            DeviceEntry(deviceId: name, name: name, address: name == "Unreachable" ? nil : "192.0.2.1",
                        paired: name == "Saved", favorite: false, online: true, connectionType: "direct",
                        permissions: nil, canConnect: false, canWake: false)
        }
        XCTAssertEqual(store.pairingChoices.map(\.name), ["Office"])
    }
}

extension DesktopTests {
    func testAutoShareRequiresExplicitConsentAndReadyNetwork() {
        var settings = AppSettings()
        XCTAssertFalse(settings.shouldStartSharing(registered: true, networkReady: true))
        settings.shareAtLogin = true
        XCTAssertFalse(settings.shouldStartSharing(registered: false, networkReady: true))
        XCTAssertFalse(settings.shouldStartSharing(registered: true, networkReady: false))
        XCTAssertTrue(settings.shouldStartSharing(registered: true, networkReady: true))
        settings.portableMode = true
        XCTAssertFalse(settings.shouldStartSharing(registered: true, networkReady: true))
    }

    @MainActor
    func testQuickmoteStorePersistsWorkspaceCrudAndMembershipAcrossRestarts() throws {
        let suiteName = "io.quickmote.tests.workspaces.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let zed = CatalogAppEntry(
            appId: "dev.zed.Zed",
            name: "Zed",
            hostDeviceId: "host-1",
            hostName: "Linux Box",
            osKind: "linux",
            running: true
        )
        let firefox = CatalogAppEntry(
            appId: "org.mozilla.firefox",
            name: "Firefox",
            hostDeviceId: "host-1",
            hostName: "Linux Box",
            osKind: "linux"
        )

        let store = QuickmoteStore(initialLanguage: .en, userDefaults: defaults)
        XCTAssertTrue(store.workspaces.isEmpty)

        let created = try XCTUnwrap(store.createWorkspace(name: "Coding", targets: [WorkspaceTarget(entry: zed)]))
        XCTAssertEqual(store.workspaces.count, 1)
        XCTAssertEqual(store.workspaces(containing: zed).map(\.workspaceId), [created.workspaceId])

        // Toggle second app into workspace
        XCTAssertTrue(store.toggleAppInWorkspace(firefox, workspaceId: created.workspaceId))
        XCTAssertTrue(store.isApp(firefox, in: store.workspaces[0]))

        // Reload in a fresh store instance to confirm UserDefaults persistence
        let reloaded = QuickmoteStore(initialLanguage: .pl, userDefaults: defaults)
        XCTAssertEqual(reloaded.workspaces.count, 1)
        XCTAssertEqual(reloaded.workspaces[0].name, "Coding")
        XCTAssertEqual(reloaded.workspaces[0].targets.map(\.appId), ["dev.zed.Zed", "org.mozilla.firefox"])

        // Edit workspace and verify persistence
        _ = reloaded.updateWorkspace(id: created.workspaceId, name: "Dev Suite", targets: [WorkspaceTarget(entry: firefox)])
        let afterEdit = QuickmoteStore(initialLanguage: .en, userDefaults: defaults)
        XCTAssertEqual(afterEdit.workspaces.first?.name, "Dev Suite")
        XCTAssertEqual(afterEdit.workspaces.first?.targets.map(\.appId), ["org.mozilla.firefox"])

        // Delete workspace and verify persistence
        afterEdit.deleteWorkspace(id: created.workspaceId)
        let afterDelete = QuickmoteStore(initialLanguage: .en, userDefaults: defaults)
        XCTAssertTrue(afterDelete.workspaces.isEmpty)
    }

    @MainActor
    func testRedesignedAppsComponentsAndWorkspaceEditorRenderCleanly() throws {
        _ = NSApplication.shared
        let suiteName = "io.quickmote.tests.render.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let store = QuickmoteStore(initialLanguage: .pl, userDefaults: defaults)
        let zed = CatalogAppEntry(
            appId: "dev.zed.Zed",
            name: "Zed",
            hostDeviceId: "host-1",
            hostName: "Linux Box",
            osKind: "linux",
            pinned: true,
            running: true
        )
        let blender = CatalogAppEntry(
            appId: "org.blender.Blender",
            name: "Blender",
            hostDeviceId: "host-1",
            hostName: "Linux Box",
            osKind: "linux"
        )
        store.catalogApps = [zed, blender]
        let ws = try XCTUnwrap(store.createWorkspace(name: "Programowanie", targets: [WorkspaceTarget(entry: zed)]))

        let rowView = VStack(spacing: 12) {
            CatalogAppRowView(
                entry: zed,
                memberWorkspaces: [ws],
                allWorkspaces: store.workspaces,
                s: store.strings,
                onTogglePin: {},
                onLaunch: {},
                onToggleWorkspace: { _ in },
                onNewWorkspaceWithApp: {},
                onToggleHidden: {}
            )
            CatalogAppCardView(
                entry: blender,
                memberWorkspaces: [],
                allWorkspaces: store.workspaces,
                s: store.strings,
                onTogglePin: {},
                onLaunch: {},
                onToggleWorkspace: { _ in },
                onNewWorkspaceWithApp: {},
                onToggleHidden: {}
            )
            .frame(width: 240)
        }
        .padding()
        .frame(width: 640, height: 260)

        for appearanceName in [NSAppearance.Name.aqua, .darkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: appearanceName))
            let host = NSHostingView(rootView: rowView)
            let size = NSSize(width: 640, height: 260)
            let window = NSWindow(contentRect: NSRect(origin: .zero, size: size),
                                  styleMask: [.borderless], backing: .buffered, defer: false)
            window.appearance = appearance
            host.appearance = appearance
            window.isReleasedWhenClosed = false
        window.contentView = host
            window.setContentSize(size)
            host.layoutSubtreeIfNeeded()
            XCTAssertNotNil(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        }

        let editorHost = NSHostingView(rootView: WorkspaceEditorSheet(store: store, request: .edit(ws)))
        let editorSize = NSSize(width: 520, height: 540)
        let editorWindow = NSWindow(contentRect: NSRect(origin: .zero, size: editorSize),
                                    styleMask: [.borderless], backing: .buffered, defer: false)
        editorWindow.contentView = editorHost
        editorWindow.setContentSize(editorSize)
        editorHost.layoutSubtreeIfNeeded()
        XCTAssertNotNil(editorHost.bitmapImageRepForCachingDisplay(in: editorHost.bounds))
    }

    @MainActor
    func testDesktopDropdownPopulatesAndSelectsItemsInsideSwitchToggleStyle() {
        final class Holder: ObservableObject {
            @Published var mode: AppInputMode = .background
        }
        struct Container: View {
            @ObservedObject var holder: Holder
            var body: some View {
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        HStack {
                            Text("App Input Mode")
                            Spacer()
                            DesktopDropdown(
                                title: "App Input Mode",
                                selection: $holder.mode,
                                options: [
                                    (.background, "Background"),
                                    (.foreground, "Foreground"),
                                ]
                            )
                        }
                    }
                    .padding(14)
                    .desktopPanel()
                    .padding(20)
                }
                .toggleStyle(.switch)
                .frame(width: 420, height: 160)
            }
        }

        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)
        if !app.isRunning {
            app.finishLaunching()
        }
        let holder = Holder()
        let host = NSHostingView(rootView: Container(holder: holder))
        let size = NSSize(width: 420, height: 160)
        let window = NSWindow(
            contentRect: NSRect(origin: NSPoint(x: 100, y: 100), size: size),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.setContentSize(size)
        window.orderBack(nil)
        host.layoutSubtreeIfNeeded()

        var observedTitles: [String] = []
        let observer = NotificationCenter.default.addObserver(
            forName: NSMenu.didBeginTrackingNotification,
            object: nil,
            queue: nil
        ) { note in
            guard let menu = note.object as? NSMenu else { return }
            observedTitles = menu.items.filter(\.isEnabled).map(\.title)
            let cancelTimer = Timer(timeInterval: 0.01, repeats: false) { [weak menu] _ in
                guard let menu else { return }
                if let targetIndex = menu.items.firstIndex(where: { $0.title == "Foreground" }) {
                    menu.performActionForItem(at: targetIndex)
                }
                menu.cancelTrackingWithoutAnimation()
            }
            RunLoop.main.add(cancelTimer, forMode: .common)
        }
        defer {
            NotificationCenter.default.removeObserver(observer)
            window.close()
        }

        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        for y in stride(from: 95.0, through: 135.0, by: 5.0) {
            if !observedTitles.isEmpty { break }
            let pt = NSPoint(x: 340, y: y)
            if let down = NSEvent.mouseEvent(
                with: .leftMouseDown,
                location: pt,
                modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber,
                context: nil,
                eventNumber: 1,
                clickCount: 1,
                pressure: 1
            ),
                let up = NSEvent.mouseEvent(
                    with: .leftMouseUp,
                    location: pt,
                    modifierFlags: [],
                    timestamp: ProcessInfo.processInfo.systemUptime + 0.01,
                    windowNumber: window.windowNumber,
                    context: nil,
                    eventNumber: 2,
                    clickCount: 1,
                    pressure: 0
                )
            {
                window.sendEvent(down)
                window.sendEvent(up)
                RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            }
        }
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))

        XCTAssertEqual(observedTitles, ["Background", "Foreground"])
        XCTAssertEqual(holder.mode, .foreground)
    }
}
