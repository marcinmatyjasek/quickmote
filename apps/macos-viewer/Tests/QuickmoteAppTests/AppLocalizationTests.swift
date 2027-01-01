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

        XCTAssertEqual(en.pairButton, "Pair")
        XCTAssertEqual(pl.pairButton, "Paruj")
        XCTAssertEqual(en.pairWithDeviceTitle, "Pair with Device")
        XCTAssertEqual(pl.pairWithDeviceTitle, "Paruj z urządzeniem")
        XCTAssertEqual(en.pairingCodePlaceholder, "e.g. ABCD-2345")
        XCTAssertEqual(pl.pairingCodePlaceholder, "np. ABCD-2345")
        XCTAssertEqual(en.openPrivacySettings, "Open Screen Recording Settings")
        XCTAssertEqual(pl.openPrivacySettings, "Otwórz ustawienia nagrywania ekranu")
        XCTAssertEqual(en.hostPairedNotice, "Paired new client")
        XCTAssertEqual(pl.hostPairedNotice, "Sparowano nowego klienta")
        XCTAssertNotEqual(en.pairWithCodeInstructions, pl.pairWithCodeInstructions)
        XCTAssertFalse(en.pairWithCodeInstructions.isEmpty)
        XCTAssertFalse(pl.pairWithCodeInstructions.isEmpty)
        XCTAssertNotEqual(en.macPermissionsCardTitle, pl.macPermissionsCardTitle)
        XCTAssertNotEqual(en.accessibilityPermissionLabel, pl.accessibilityPermissionLabel)
        XCTAssertNotEqual(en.inputMonitoringPermissionLabel, pl.inputMonitoringPermissionLabel)
        XCTAssertNotEqual(en.screenRecordingPermissionLabel, pl.screenRecordingPermissionLabel)
        XCTAssertNotEqual(en.gesturePermissionBanner, pl.gesturePermissionBanner)
        XCTAssertNotEqual(en.gestureMonitoringBanner, pl.gestureMonitoringBanner)
        XCTAssertNotEqual(en.showRunningApp, pl.showRunningApp)
        XCTAssertFalse(en.gesturePermissionBanner.contains(en.inputMonitoringPermissionLabel))
        XCTAssertFalse(pl.gesturePermissionBanner.contains(pl.inputMonitoringPermissionLabel))
        XCTAssertNotEqual(en.permissionGrantedBadge, pl.permissionGrantedBadge)
        XCTAssertNotEqual(en.permissionMissingBadge, pl.permissionMissingBadge)
        XCTAssertNotEqual(en.openAccessibilitySettings, pl.openAccessibilitySettings)
        XCTAssertNotEqual(en.openInputMonitoringSettings, pl.openInputMonitoringSettings)
        XCTAssertNotEqual(en.qualityProfileLabel, pl.qualityProfileLabel)
        XCTAssertNotEqual(en.qualityProfileAuto, pl.qualityProfileAuto)
        XCTAssertNotEqual(en.qualityProfileCoding, pl.qualityProfileCoding)
        XCTAssertNotEqual(en.qualityProfileBalanced, pl.qualityProfileBalanced)
        XCTAssertNotEqual(en.qualityProfileUltraLowLatency, pl.qualityProfileUltraLowLatency)
        XCTAssertNotEqual(en.qualityProfileMaxQuality, pl.qualityProfileMaxQuality)
        XCTAssertNotEqual(en.resolutionScaleLabel, pl.resolutionScaleLabel)
        XCTAssertNotEqual(en.resolutionScaleAuto, pl.resolutionScaleAuto)
        XCTAssertNotEqual(en.resolutionScaleNative, pl.resolutionScaleNative)
        XCTAssertNotEqual(en.maxBitrateLabel, pl.maxBitrateLabel)
        XCTAssertNotEqual(en.maxBitrateHelp, pl.maxBitrateHelp)

        XCTAssertEqual(en.workspaceCreate, "New Workspace")
        XCTAssertEqual(pl.workspaceCreate, "Nowa przestrzeń")
        XCTAssertNotEqual(en.workspaceCreateTitle, pl.workspaceCreateTitle)
        XCTAssertNotEqual(en.workspaceEdit, pl.workspaceEdit)
        XCTAssertNotEqual(en.workspaceEditTitle, pl.workspaceEditTitle)
        XCTAssertNotEqual(en.workspaceDelete, pl.workspaceDelete)
        XCTAssertNotEqual(en.workspaceDeleteConfirmTitle, pl.workspaceDeleteConfirmTitle)
        XCTAssertNotEqual(en.workspaceDeleteConfirmMessage, pl.workspaceDeleteConfirmMessage)
        XCTAssertNotEqual(en.workspaceNameLabel, pl.workspaceNameLabel)
        XCTAssertNotEqual(en.workspaceNamePlaceholder, pl.workspaceNamePlaceholder)
        XCTAssertNotEqual(en.workspaceSelectAppsLabel, pl.workspaceSelectAppsLabel)
        XCTAssertNotEqual(en.workspaceSelectedCount, pl.workspaceSelectedCount)
        XCTAssertNotEqual(en.workspaceAddTo, pl.workspaceAddTo)
        XCTAssertNotEqual(en.workspaceNewWithApp, pl.workspaceNewWithApp)
        XCTAssertNotEqual(en.workspaceNoAppsToAdd, pl.workspaceNoAppsToAdd)
        XCTAssertNotEqual(en.workspaceHostOfflineBadge, pl.workspaceHostOfflineBadge)
        XCTAssertNotEqual(en.workspaceTargetUnavailableBadge, pl.workspaceTargetUnavailableBadge)
        XCTAssertNotEqual(en.workspaceSave, pl.workspaceSave)
        XCTAssertNotEqual(en.workspaceCancel, pl.workspaceCancel)
        XCTAssertNotEqual(en.catalogMoreActions, pl.catalogMoreActions)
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
