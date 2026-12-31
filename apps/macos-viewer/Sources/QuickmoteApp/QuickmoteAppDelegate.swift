import AppKit
import Combine
import Foundation
import QuickmoteAppCore
import SwiftUI

/// AppKit application delegate managing the native macOS Menu Bar `NSStatusItem`,
/// main SwiftUI window lifecycle (hide on close, restore on reopen), and clean child process shutdown.
@MainActor
final class QuickmoteAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let store: QuickmoteStore
    private var mainWindow: NSWindow?
    private var statusItem: NSStatusItem?
    private var cancellables: Set<AnyCancellable> = []

    init(initialLanguage: AppLanguage?) {
        self.store = QuickmoteStore(initialLanguage: initialLanguage)
        super.init()
    }

    static func isLoginLaunch(_ event: NSAppleEventDescriptor?) -> Bool {
        guard let event, event.eventID == AEEventID(kAEOpenApplication) else { return false }
        return event.paramDescriptor(forKeyword: AEKeyword(keyAEPropData))?.enumCodeValue
            == OSType(keyAELaunchedAsLogInItem)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        setupApplicationMenu()
        setupStatusBarItem()
        setupMainWindow()
        observeStoreForMenuUpdates()

        let login = Self.isLoginLaunch(NSAppleEventManager.shared().currentAppleEvent)
        store.startAutoRefresh(atLogin: login)
        if !login { showMainWindow() }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        store.refreshAll(silent: true, skipIfBusy: true)
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag {
            showMainWindow()
        }
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // Keep the Menu Bar status item active when the main window is closed.
        false
    }

    func applicationWillTerminate(_ notification: Notification) {
        store.shutdownAllProcesses()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        // Hide the window instead of destroying it so the Menu Bar item remains responsive.
        sender.orderOut(nil)
        return false
    }

    // MARK: - Main Window

    private func setupMainWindow() {
        let rootView = MainWindowView(store: store)
        let hostingView = NSHostingView(rootView: rootView)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 980, height: 680),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = store.strings.appName
        window.minSize = NSSize(width: 860, height: 600)
        window.titlebarAppearsTransparent = false
        window.contentView = hostingView
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.center()
        self.mainWindow = window
    }

    @objc private func showMainWindow() {
        if mainWindow == nil {
            setupMainWindow()
        }
        mainWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    // MARK: - Menu Bar (`NSStatusItem`)

    private func setupStatusBarItem() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.statusItem = item
        updateStatusBarIcon()
        rebuildStatusBarMenu()
    }

    private func observeStoreForMenuUpdates() {
        store.$hostState
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.updateStatusBarIcon()
                self?.rebuildStatusBarMenu()
            }
            .store(in: &cancellables)

        store.$devices
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.rebuildStatusBarMenu()
            }
            .store(in: &cancellables)

        store.$catalogApps
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.rebuildStatusBarMenu()
            }
            .store(in: &cancellables)

        store.$activeSessionIds.combineLatest(store.$waiting)
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.rebuildStatusBarMenu()
            }
            .store(in: &cancellables)

        store.$settings
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.mainWindow?.title = self?.store.strings.appName ?? "Quickmote"
                self?.rebuildStatusBarMenu()
            }
            .store(in: &cancellables)
    }

    private func updateStatusBarIcon() {
        guard let button = statusItem?.button else { return }
        let symbolName: String
        switch store.hostState {
        case .clientConnected:
            symbolName = "display.2"
        case .listening:
            symbolName = "desktopcomputer.and.arrow.down"
        case .starting:
            symbolName = "desktopcomputer"
        case .stopped, .error:
            symbolName = "desktopcomputer"
        }

        let image = NSImage(systemSymbolName: symbolName, accessibilityDescription: "Quickmote")
            ?? NSImage(systemSymbolName: "desktopcomputer", accessibilityDescription: "Quickmote")
        image?.isTemplate = true
        button.image = image
        button.toolTip = hostStatusSummaryText()
    }

    private func hostStatusSummaryText() -> String {
        let s = store.strings
        switch store.hostState {
        case .stopped:
            return "\(s.menuHostStatusPrefix): \(s.hostStopped)"
        case .starting:
            return "\(s.menuHostStatusPrefix): \(s.hostStarting)"
        case .listening(let address, _):
            return "\(s.menuHostStatusPrefix): \(s.hostListening) (\(address))"
        case .clientConnected(let address, _):
            return "\(s.menuHostStatusPrefix): \(s.hostClientConnected) (\(address))"
        case .error(let message):
            return "\(s.hostErrorPrefix): \(message)"
        }
    }

    private func rebuildStatusBarMenu() {
        let s = store.strings
        let menu = NSMenu()

        // Host live status line
        let statusInfo = NSMenuItem(title: hostStatusSummaryText(), action: nil, keyEquivalent: "")
        statusInfo.isEnabled = false
        menu.addItem(statusInfo)

        // Toggle incoming connections
        let toggleHostItem = NSMenuItem(
            title: s.menuAcceptIncoming,
            action: #selector(toggleHostAction),
            keyEquivalent: ""
        )
        toggleHostItem.target = self
        toggleHostItem.state = store.hostState.isRunning ? .on : .off
        if !store.guest { menu.addItem(toggleHostItem) }

        menu.addItem(.separator())

        // Favorites & Paired devices for one-click Connect / Disconnect
        let favorites = store.devices.filter { $0.favorite && $0.paired }
        let otherPaired = store.devices.filter { !$0.favorite && $0.paired }

        if favorites.isEmpty && otherPaired.isEmpty {
            let emptyItem = NSMenuItem(title: s.menuNoPairedDevices, action: nil, keyEquivalent: "")
            emptyItem.isEnabled = false
            menu.addItem(emptyItem)
        } else {
            if !favorites.isEmpty {
                let header = NSMenuItem(title: s.menuFavoritesHeader, action: nil, keyEquivalent: "")
                header.isEnabled = false
                menu.addItem(header)
                for device in favorites {
                    menu.addItem(makeDeviceMenuItem(device: device, strings: s))
                }
            }
            if !otherPaired.isEmpty {
                if !favorites.isEmpty {
                    menu.addItem(.separator())
                }
                let header = NSMenuItem(title: s.menuPairedHeader, action: nil, keyEquivalent: "")
                header.isEnabled = false
                menu.addItem(header)
                for device in otherPaired {
                    menu.addItem(makeDeviceMenuItem(device: device, strings: s))
                }
            }
        }

        // Pinned Seamless Apps quick-launch items (launch directly in background without flashing manager window)
        let pinnedApps = store.pinnedCatalogApps
        if !pinnedApps.isEmpty {
            menu.addItem(.separator())
            let header = NSMenuItem(title: s.menuPinnedAppsHeader, action: nil, keyEquivalent: "")
            header.isEnabled = false
            menu.addItem(header)
            for app in pinnedApps {
                let title = app.running ? "● \(app.name) (\(app.hostName))" : "\(app.name) (\(app.hostName))"
                let item = NSMenuItem(
                    title: title,
                    action: #selector(launchPinnedAppMenuItem(_:)),
                    keyEquivalent: ""
                )
                item.target = self
                item.representedObject = app.id
                menu.addItem(item)
            }
        }

        menu.addItem(.separator())

        // Open main window
        let openItem = NSMenuItem(
            title: s.menuOpenApp,
            action: #selector(showMainWindow),
            keyEquivalent: "o"
        )
        openItem.target = self
        menu.addItem(openItem)

        // Language submenu (EN / PL)
        let langMenuItem = NSMenuItem(title: s.menuLanguage, action: nil, keyEquivalent: "")
        let langSubmenu = NSMenu(title: s.menuLanguage)

        let enItem = NSMenuItem(
            title: "English (EN)",
            action: #selector(selectEnglishAction),
            keyEquivalent: ""
        )
        enItem.target = self
        enItem.state = store.settings.language == .en ? .on : .off
        langSubmenu.addItem(enItem)

        let plItem = NSMenuItem(
            title: "Polski (PL)",
            action: #selector(selectPolishAction),
            keyEquivalent: ""
        )
        plItem.target = self
        plItem.state = store.settings.language == .pl ? .on : .off
        langSubmenu.addItem(plItem)

        langMenuItem.submenu = langSubmenu
        menu.addItem(langMenuItem)

        menu.addItem(.separator())

        // Quit (Menu Bar explicit full quit)
        let quitItem = NSMenuItem(
            title: s.menuQuit,
            action: #selector(quitFromMenuBarAction),
            keyEquivalent: ""
        )
        quitItem.target = self
        menu.addItem(quitItem)

        statusItem?.menu = menu
    }

    private func makeDeviceMenuItem(device: DeviceEntry, strings s: AppStrings) -> NSMenuItem {
        let active = store.isConnected(deviceId: device.deviceId)
        let actionWord = active ? (store.waiting[device.deviceId] == nil ? s.disconnect : s.cancel) : s.connect
        let indicator = active ? "●" : (device.online ? "●" : "○")
        let title = "\(indicator) \(device.name) — \(actionWord)"
        let item = NSMenuItem(
            title: title,
            action: #selector(connectOrDisconnectMenuDevice(_:)),
            keyEquivalent: ""
        )
        item.target = self
        item.representedObject = device.deviceId
        item.isEnabled = active || (device.canConnect && device.address != nil)
        return item
    }

    @objc private func toggleHostAction() {
        store.toggleHost()
    }

    @objc private func connectOrDisconnectMenuDevice(_ sender: NSMenuItem) {
        guard let deviceId = sender.representedObject as? String else { return }
        if store.isConnected(deviceId: deviceId) {
            store.disconnect(deviceId: deviceId)
        } else if let device = store.devices.first(where: { $0.deviceId == deviceId }) {
            store.connect(to: device)
        }
    }

    @objc private func launchPinnedAppMenuItem(_ sender: NSMenuItem) {
        guard let entryId = sender.representedObject as? String,
              let entry = store.pinnedCatalogApps.first(where: { $0.id == entryId })
        else {
            return
        }
        // Launches directly without calling showMainWindow(), keeping manager out of the way.
        store.launchCatalogApp(entry)
    }

    @objc private func selectEnglishAction() {
        store.settings.language = .en
    }

    @objc private func selectPolishAction() {
        store.settings.language = .pl
    }

    /// Routed from the Application Menu `Command+Q` shortcut: when a remote Seamless Apps or
    /// viewer window is key (even with input capture off or view-only), closes/detaches ONLY that
    /// remote window and NEVER terminates Quickmote, the host server, or sibling windows.
    @objc private func quitAction() {
        let keyWindow = NSApp.keyWindow
        let isRemote = store.isRemoteViewerWindow(keyWindow)
        let decision = CommandQPolicy.decide(
            isKeyWindowRemoteViewer: isRemote,
            inputCaptureActive: false,
            viewOnly: false
        )
        switch decision {
        case .closeFocusedRemoteWindow:
            store.closeFocusedRemoteViewerWindow(keyWindow)
        case .terminateApplication:
            quitFromMenuBarAction()
        }
    }

    /// Explicit full quit invoked from the Menu Bar or manager window.
    @objc private func quitFromMenuBarAction() {
        store.shutdownAllProcesses()
        NSApp.terminate(nil)
    }

    // MARK: - Application Main Menu (enables standard Cmd+C/V/X/A & Cmd+Q in SwiftUI fields)

    private func setupApplicationMenu() {
        let mainMenu = NSMenu()

        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(NSMenuItem(title: "Hide Quickmote", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h"))
        appMenu.addItem(.separator())
        let quit = NSMenuItem(title: "Quit Quickmote", action: #selector(quitAction), keyEquivalent: "q")
        quit.target = self
        appMenu.addItem(quit)
        appMenuItem.submenu = appMenu
        mainMenu.addItem(appMenuItem)

        let editMenuItem = NSMenuItem()
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(NSMenuItem(title: "Undo", action: Selector(("undo:")), keyEquivalent: "z"))
        editMenu.addItem(NSMenuItem(title: "Redo", action: Selector(("redo:")), keyEquivalent: "Z"))
        editMenu.addItem(.separator())
        editMenu.addItem(NSMenuItem(title: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x"))
        editMenu.addItem(NSMenuItem(title: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c"))
        editMenu.addItem(NSMenuItem(title: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v"))
        editMenu.addItem(NSMenuItem(title: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a"))
        editMenuItem.submenu = editMenu
        mainMenu.addItem(editMenuItem)

        let windowMenuItem = NSMenuItem()
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(NSMenuItem(title: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w"))
        windowMenu.addItem(NSMenuItem(title: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m"))
        windowMenuItem.submenu = windowMenu
        mainMenu.addItem(windowMenuItem)

        NSApp.mainMenu = mainMenu
    }
}
