import XCTest
@testable import QuickmoteAppCore

final class AppLocalizationTests: XCTestCase {
    func testEnglishAndPolishStringsAreCompleteAndDistinct() {
        let en = AppStrings.forLanguage(.en)
        let pl = AppStrings.forLanguage(.pl)

        XCTAssertEqual(en.appName, "Quickmote")
        XCTAssertEqual(pl.appName, "Quickmote")

        XCTAssertEqual(en.tabDevices, "Devices")
        XCTAssertEqual(pl.tabDevices, "Urządzenia")

        XCTAssertEqual(en.tabDiagnostics, "Diagnostics")
        XCTAssertEqual(pl.tabDiagnostics, "Diagnostyka")

        XCTAssertEqual(en.tabSettings, "Settings")
        XCTAssertEqual(pl.tabSettings, "Ustawienia")

        XCTAssertEqual(en.favoritesSection, "Favorites")
        XCTAssertEqual(pl.favoritesSection, "Ulubione")

        XCTAssertEqual(en.otherDevicesSection, "Other Devices")
        XCTAssertEqual(pl.otherDevicesSection, "Inne urządzenia")

        XCTAssertEqual(en.connect, "Connect")
        XCTAssertEqual(pl.connect, "Połącz")

        XCTAssertEqual(en.disconnect, "Disconnect")
        XCTAssertEqual(pl.disconnect, "Rozłącz")

        XCTAssertEqual(en.pairDeviceQr, "Pair Device (QR)")
        XCTAssertEqual(pl.pairDeviceQr, "Paruj urządzenie (QR)")

        XCTAssertEqual(en.addDevice, "Add Device")
        XCTAssertEqual(pl.addDevice, "Dodaj urządzenie")

        XCTAssertEqual(en.permissions, "Permissions")
        XCTAssertEqual(pl.permissions, "Uprawnienia")

        XCTAssertEqual(en.revoke, "Revoke Access")
        XCTAssertEqual(pl.revoke, "Cofnij dostęp")

        XCTAssertEqual(en.wake, "Wake")
        XCTAssertEqual(pl.wake, "Wybudź")

        XCTAssertTrue(en.wakePlannedTooltip.contains("0.3"))
        XCTAssertTrue(pl.wakePlannedTooltip.contains("0.3"))

        XCTAssertNotEqual(en.acceptIncomingConnections, pl.acceptIncomingConnections)
        XCTAssertNotEqual(en.searchPlaceholder, pl.searchPlaceholder)
        XCTAssertNotEqual(en.menuOpenApp, pl.menuOpenApp)
        XCTAssertNotEqual(en.menuQuit, pl.menuQuit)
        XCTAssertNotEqual(en.emptyDevicesTitle, pl.emptyDevicesTitle)
        XCTAssertNotEqual(en.copyAction, pl.copyAction)
    }

    func testAppLanguageParsing() {
        XCTAssertEqual(AppLanguage.parse("en"), .en)
        XCTAssertEqual(AppLanguage.parse("EN"), .en)
        XCTAssertEqual(AppLanguage.parse("pl"), .pl)
        XCTAssertEqual(AppLanguage.parse(" PL "), .pl)
        XCTAssertNil(AppLanguage.parse("fr"))
        XCTAssertNil(AppLanguage.parse(""))
    }
}
