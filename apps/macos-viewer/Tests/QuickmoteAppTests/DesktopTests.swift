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

    func testGestureCaptureRequiresOptInAndWaitingStatusUsesCurrentLanguage() throws {
        let settings = try JSONDecoder().decode(AppSettings.self, from: Data("{}".utf8))
        XCTAssertFalse(settings.captureGestures)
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
}
