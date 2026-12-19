import AppKit
import QuickmoteAppCore
import SwiftUI
import XCTest
@testable import Quickmote

final class DesktopTests: XCTestCase {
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
