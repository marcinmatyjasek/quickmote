import AppKit
import Foundation
import QuickmoteViewerCore

/// Public entry point launching the native macOS Quickmote remote viewer run loop.
///
/// Shared by both the standalone `QuickmoteViewer` CLI binary and the bundled `Quickmote.app`
/// executable so viewer windows launched from `Quickmote.app` execute under the main app's
/// `io.quickmote.app` bundle identity and macOS Accessibility / Input Monitoring TCC grants.
public enum QuickmoteViewerEntry {
    @MainActor
    public static func run(options: ViewerCliOptions) {
        let app = NSApplication.shared
        let delegate = ViewerAppDelegate(options: options)
        app.delegate = delegate
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}
