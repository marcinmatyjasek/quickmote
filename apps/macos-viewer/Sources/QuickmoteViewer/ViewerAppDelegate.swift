import AppKit
import Combine
import QuickmoteViewerCore
import SwiftUI

/// AppKit lifecycle delegate creating the native macOS window, menu bar,
/// keyboard shortcut monitor (`D` to toggle diagnostics), and stdin reader.
@MainActor
final class ViewerAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let state: ViewerState
    private var window: NSWindow?
    private var keyMonitor: Any?
    private var titleCancellable: AnyCancellable?

    init(options: ViewerCliOptions) {
        self.state = ViewerState(options: options)
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        setupMenuBar()

        let contentView = ViewerWindowView(state: state)
        let hostingView = NSHostingView(rootView: contentView)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = state.effectiveWindowTitle
        window.minSize = NSSize(width: 640, height: 360)
        window.backgroundColor = .black
        window.contentView = hostingView
        window.delegate = self
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window

        state.onRequestClose = { [weak window] in
            window?.close()
        }

        titleCancellable = state.$language.sink { [weak self] _ in
            guard let self else { return }
            self.window?.title = self.state.effectiveWindowTitle
        }

        installKeyboardMonitor()
        NSApp.activate(ignoringOtherApps: true)
        state.startPipeReader()
    }

    func applicationWillTerminate(_ notification: Notification) {
        state.stopPipeReader()
        if let keyMonitor {
            NSEvent.removeMonitor(keyMonitor)
            self.keyMonitor = nil
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func windowWillClose(_ notification: Notification) {
        state.stopPipeReader()
    }

    @objc private func toggleDiagnosticsAction() {
        state.toggleHud()
    }

    @objc private func toggleLanguageAction() {
        state.toggleLanguage()
    }

    private func installKeyboardMonitor() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self else { return event }
            let modifiers = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if modifiers.isEmpty || modifiers == .shift {
                if let chars = event.charactersIgnoringModifiers?.lowercased(), chars == "d" {
                    self.state.toggleHud()
                    return nil
                }
            }
            return event
        }
    }

    private func setupMenuBar() {
        let mainMenu = NSMenu()

        // Application menu
        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()
        let quitItem = NSMenuItem(
            title: "Quit QuickmoteViewer",
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q"
        )
        appMenu.addItem(quitItem)
        appMenuItem.submenu = appMenu
        mainMenu.addItem(appMenuItem)

        // View menu
        let viewMenuItem = NSMenuItem()
        let viewMenu = NSMenu(title: "View")

        let toggleHudItem = NSMenuItem(
            title: "Toggle Diagnostics",
            action: #selector(toggleDiagnosticsAction),
            keyEquivalent: "d"
        )
        toggleHudItem.keyEquivalentModifierMask = []
        toggleHudItem.target = self
        viewMenu.addItem(toggleHudItem)

        let toggleLangItem = NSMenuItem(
            title: "Switch Language (EN/PL)",
            action: #selector(toggleLanguageAction),
            keyEquivalent: "l"
        )
        toggleLangItem.target = self
        viewMenu.addItem(toggleLangItem)

        viewMenuItem.submenu = viewMenu
        mainMenu.addItem(viewMenuItem)

        NSApp.mainMenu = mainMenu
    }
}
