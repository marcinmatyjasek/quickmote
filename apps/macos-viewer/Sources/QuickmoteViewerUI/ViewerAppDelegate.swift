import AppKit
import Foundation
import QuickmoteViewerCore

/// Standalone `NSApplicationDelegate` wrapping [`ViewerSessionWindowController`] for the
/// `QuickmoteViewer` CLI binary (used when `quickmote-cli` runs from the terminal).
@MainActor
final class ViewerAppDelegate: NSObject, NSApplicationDelegate {
    private let controller: ViewerSessionWindowController

    init(options: ViewerCliOptions) {
        self.controller = ViewerSessionWindowController(options: options)
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        setupMenuBar()
        controller.show()
    }

    func applicationWillTerminate(_ notification: Notification) {
        controller.cleanup()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    @objc private func toggleDiagnosticsAction() {
        controller.toggleHud()
    }

    @objc private func toggleLanguageAction() {
        controller.toggleLanguage()
    }

    @objc private func toggleInputCaptureAction() {
        controller.toggleInputCapture()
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
        toggleHudItem.keyEquivalentModifierMask = [.control, .option]
        toggleHudItem.target = self
        viewMenu.addItem(toggleHudItem)

        let toggleLangItem = NSMenuItem(
            title: "Switch Language (EN/PL)",
            action: #selector(toggleLanguageAction),
            keyEquivalent: "l"
        )
        toggleLangItem.keyEquivalentModifierMask = [.control, .option]
        toggleLangItem.target = self
        viewMenu.addItem(toggleLangItem)

        if controller.isInputEnabled {
            let toggleInputItem = NSMenuItem(
                title: "Toggle Keyboard Capture",
                action: #selector(toggleInputCaptureAction),
                keyEquivalent: "\u{1B}"
            )
            toggleInputItem.keyEquivalentModifierMask = [.control, .option]
            toggleInputItem.target = self
            viewMenu.addItem(toggleInputItem)
        }

        viewMenuItem.submenu = viewMenu
        mainMenu.addItem(viewMenuItem)

        NSApp.mainMenu = mainMenu
    }
}
