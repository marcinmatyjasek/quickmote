import Foundation

/// Complete English (`en`) and Polish (`pl`) localized strings for the Quickmote macOS app.
public struct AppStrings: Equatable, Sendable {
    public let appName: String
    public let subtitle: String

    // Tabs
    public let tabDevices: String
    public let tabApps: String
    public let tabWorkspaces: String
    public let tabDiagnostics: String
    public let tabSettings: String

    // Host status and access
    public let acceptIncomingConnections: String
    public let hostStopped: String
    public let hostStarting: String
    public let hostListening: String
    public let hostClientConnected: String
    public let hostErrorPrefix: String
    public let hostPairedNotice: String
    public let hostScreenRecordingDenied: String
    public let openPrivacySettings: String
    public let openAccessibilitySettings: String
    public let openInputMonitoringSettings: String
    public let macPermissionsCardTitle: String
    public let accessibilityPermissionLabel: String
    public let accessibilityPermissionDesc: String
    public let inputMonitoringPermissionLabel: String
    public let inputMonitoringPermissionDesc: String
    public let screenRecordingPermissionLabel: String
    public let screenRecordingPermissionDesc: String
    public let permissionGrantedBadge: String
    public let permissionMissingBadge: String
    public let gesturePermissionBanner: String
    public let gestureMonitoringBanner: String
    public let showRunningApp: String
    public let addressLabel: String
    public let fingerprintLabel: String
    public let notAvailable: String
    public let copyAction: String
    public let copiedFeedback: String
    public let refreshAction: String

    // Desktop navigation and device list
    public let thisComputer: String
    public let incomingAccess: String
    public let pairingCode: String
    public let allDevices: String
    public let noMatches: String
    public let resetFilter: String
    public let moreActions: String
    public let copyAddress: String
    public let searchPlaceholder: String
    public let favoritesSection: String
    public let otherDevicesSection: String
    public let connect: String
    public let disconnect: String
    public let connecting: String
    public let connectedBadge: String
    public let pairDeviceQr: String
    public let pairButton: String
    public let pairWithDeviceTitle: String
    public let pairWithCodeTab: String
    public let manualAddTab: String
    public let pairWithCodeInstructions: String
    public let pairingCodeFieldLabel: String
    public let pairingCodePlaceholder: String
    public let optionalLabel: String
    public let addDevice: String
    public let addOrPairButton: String
    public let permissions: String
    public let revoke: String
    public let wake: String
    public let wakePlannedTooltip: String
    public let onlineStatus: String
    public let offlineStatus: String
    public let pairedBadge: String
    public let unpairedBadge: String
    public let directBadge: String
    public let relayedBadge: String
    public let manualBadge: String
    public let favoriteToggleTooltip: String
    public let emptyDevicesTitle: String
    public let emptyDevicesSubtitle: String
    public let revokeConfirmTitle: String
    public let revokeConfirmMessage: String
    public let cancel: String
    public let save: String
    public let close: String

    // Permissions
    public let permissionsSheetTitle: String
    public let permissionView: String
    public let permissionViewDesc: String
    public let permissionControl: String
    public let permissionControlDesc: String
    public let permissionClipboard: String
    public let permissionClipboardDesc: String

    // Pairing sheet
    public let pairingSheetTitle: String
    public let generateCodeButton: String
    public let regenerateCodeButton: String
    public let pairingCodeLabel: String
    public let expiresInPrefix: String
    public let expiredLabel: String
    public let copyCode: String
    public let copyQrUri: String
    public let acceptClientSectionTitle: String
    public let acceptClientCodeField: String
    public let acceptClientNameField: String
    public let acceptClientFingerprintField: String
    public let acceptClientButton: String
    public let pairingAcceptedBanner: String
    public let confirmationCodeLabel: String
    public let hostAddressUsedLabel: String

    // Add device sheet
    public let addDeviceSheetTitle: String
    public let pasteQrUriLabel: String
    public let pasteQrUriPlaceholder: String
    public let parseQrUriButton: String
    public let qrParsedSuccess: String
    public let deviceNameLabel: String
    public let deviceAddressLabel: String
    public let deviceFingerprintLabel: String
    public let markFavoriteToggle: String
    public let addDeviceSubmit: String

    // Diagnostics view
    public let diagnosticsTitle: String
    public let platformCardTitle: String
    public let encodersCardTitle: String
    public let decodersCardTitle: String
    public let tailscaleCardTitle: String
    public let resourcesCardTitle: String
    public let trustCardTitle: String
    public let processRssLabel: String
    public let binarySizeLabel: String
    public let pairedDevicesCountLabel: String
    public let activeSessionsCountLabel: String
    public let tailscalePeersLabel: String
    public let tailscaleOnlineLabel: String
    public let tailscaleDirectLabel: String
    public let tailscaleRelayedLabel: String
    public let tailscaleAvailableLabel: String
    public let tailscaleUnavailableLabel: String
    public let localIdentityCardTitle: String
    public let storageModeLabel: String
    public let deviceIdLabel: String

    // Settings view
    public let settingsTitle: String
    public let languageLabel: String
    public let hostSectionTitle: String
    public let hostPortLabel: String
    public let hostFpsLabel: String
    public let cursorModeLabel: String
    public let cursorLocal: String
    public let cursorEmbedded: String
    public let appInputModeLabel: String
    public let appInputBackground: String
    public let appInputForeground: String
    public let appInputModeHelp: String
    public let qualityProfileLabel: String
    public let qualityProfileAuto: String
    public let qualityProfileCoding: String
    public let qualityProfileBalanced: String
    public let qualityProfileUltraLowLatency: String
    public let qualityProfileMaxQuality: String
    public let resolutionScaleLabel: String
    public let resolutionScaleAuto: String
    public let resolutionScaleNative: String
    public let resolutionScale75: String
    public let resolutionScale50: String
    public let maxBitrateLabel: String
    public let maxBitrateAutoPlaceholder: String
    public let maxBitrateHelp: String
    public let clientSectionTitle: String
    public let inputModeLabel: String
    public let inputAutoTranslate: String
    public let inputPhysical: String
    public let portableModeLabel: String
    public let portableModeHelp: String
    public let rememberPairingLabel: String
    public let allowLoopbackLabel: String
    public let allowLoopbackHelp: String
    public let binariesSectionTitle: String
    public let cliBinaryLabel: String
    public let viewerBinaryLabel: String
    public let binaryMissingWarning: String

    // Menu Bar
    public let menuOpenApp: String
    public let menuHostStatusPrefix: String
    public let menuAcceptIncoming: String
    public let menuFavoritesHeader: String
    public let menuPairedHeader: String
    public let menuNoPairedDevices: String
    public let menuPinnedAppsHeader: String
    public let menuNoPinnedApps: String
    public let menuLanguage: String
    public let menuQuit: String

    // Seamless Apps, Catalog, Workspaces, Guided Presets & Capability Notices
    public let desktopAction: String
    public let appsAction: String
    public let detailsAction: String
    public let catalogPinned: String
    public let catalogRunning: String
    public let catalogRecent: String
    public let catalogAll: String
    public let catalogListLayout: String
    public let catalogGridLayout: String
    public let catalogSearchPlaceholder: String
    public let catalogAllHosts: String
    public let catalogAllOs: String
    public let catalogPin: String
    public let catalogUnpin: String
    public let catalogHide: String
    public let catalogUnhide: String
    public let catalogShowHidden: String
    public let catalogHiddenBadge: String
    public let catalogLaunch: String
    public let catalogMoreActions: String
    public let catalogEmptyTitle: String
    public let catalogEmptySubtitle: String
    public let catalogChooseAppPrompt: String
    public let catalogRunningBadge: String
    public let catalogLoadingLabel: String
    public let catalogPermissionDeniedNotice: String
    public let catalogOlderPeerNotice: String
    public let catalogUnreachableNotice: String
    public let catalogIsolationFailedNotice: String
    public let catalogAppExitedNotice: String
    public let catalogAppExecutableMissingNotice: String
    public let catalogWindowMissingNotice: String
    public let workspacesEmptyTitle: String
    public let workspacesEmptySubtitle: String
    public let workspaceLaunchAll: String
    public let workspaceTargetsCount: String
    public let workspaceIncompleteWarning: String
    public let workspaceCreate: String
    public let workspaceCreateTitle: String
    public let workspaceEdit: String
    public let workspaceEditTitle: String
    public let workspaceDelete: String
    public let workspaceDeleteConfirmTitle: String
    public let workspaceDeleteConfirmMessage: String
    public let workspaceNameLabel: String
    public let workspaceNamePlaceholder: String
    public let workspaceSelectAppsLabel: String
    public let workspaceSelectedCount: String
    public let workspaceAddTo: String
    public let workspaceNewWithApp: String
    public let workspaceNoAppsToAdd: String
    public let workspaceHostOfflineBadge: String
    public let workspaceTargetUnavailableBadge: String
    public let workspaceSave: String
    public let workspaceCancel: String
    public let presetMyDevicesTitle: String
    public let presetMyDevicesDesc: String
    public let presetDesktopOnlyTitle: String
    public let presetDesktopOnlyDesc: String
    public let presetAppsOnlyTitle: String
    public let presetAppsOnlyDesc: String
    public let presetSelectedAppsTitle: String
    public let presetSelectedAppsDesc: String
    public let presetViewOnlyTitle: String
    public let presetViewOnlyDesc: String
    public let presetCustomTitle: String
    public let presetCustomDesc: String
    public let permissionPresetLabel: String
    public let missingGrantsHeader: String
    public let allGrantsSatisfied: String
    public let noticeOlderPeerTitle: String
    public let noticeOlderPeerDesc: String
    public let noticeMissingPermissionTitle: String
    public let noticeMissingPermissionDesc: String
    public let noticeMacOs13AppsTitle: String
    public let noticeMacOs13AppsDesc: String
    public let noticeOfflineTitle: String
    public let noticeOfflineDesc: String
    public let noticeLimitedSessionsTitle: String
    public let noticeLimitedSessionsDesc: String
    public let defaultDeviceActionLabel: String
    public let startupTabLabel: String
    public let cornerDwellLabel: String
    public let preferredScaleModeLabel: String
    public let gameModeLabel: String

    public static func forLanguage(_ language: AppLanguage) -> AppStrings {
        switch language {
        case .en: return .english
        case .pl: return .polish
        }
    }

    public static let english = AppStrings(
        appName: "Quickmote",
        subtitle: "Fast peer-to-peer remote desktop over Tailscale",
        tabDevices: "Devices",
        tabApps: "Apps",
        tabWorkspaces: "Workspaces",
        tabDiagnostics: "Diagnostics",
        tabSettings: "Settings",
        acceptIncomingConnections: "Accept incoming connections",
        hostStopped: "Host off",
        hostStarting: "Starting host…",
        hostListening: "Listening for connections",
        hostClientConnected: "Client connected",
        hostErrorPrefix: "Host error",
        hostPairedNotice: "Paired new client",
        hostScreenRecordingDenied: "macOS blocked sharing this Mac’s screen. Enable Screen Recording for the copy of Quickmote shown in Finder, then reconnect from the other device. Reopen Quickmote if macOS asks.",
        openPrivacySettings: "Open Screen Recording Settings",
        openAccessibilitySettings: "Open Accessibility Settings",
        openInputMonitoringSettings: "Open Input Monitoring Settings",
        macPermissionsCardTitle: "macOS Privacy Permissions",
        accessibilityPermissionLabel: "Accessibility",
        accessibilityPermissionDesc: "Blocks local macOS Mission Control / Spaces gestures during remote sessions and enables macOS host input.",
        inputMonitoringPermissionLabel: "Input Monitoring",
        inputMonitoringPermissionDesc: "Only needed if gesture capture still fails after granting Accessibility.",
        screenRecordingPermissionLabel: "Screen Recording",
        screenRecordingPermissionDesc: "Required when accepting incoming remote desktop connections on this Mac.",
        permissionGrantedBadge: "Granted",
        permissionMissingBadge: "Required",
        gesturePermissionBanner: "This copy of Quickmote lacks Accessibility access. If the switch is already on, remove the old entry and add the app shown in Finder.",
        gestureMonitoringBanner: "Gesture capture is unavailable. Enable Input Monitoring for this copy of Quickmote.",
        showRunningApp: "Show app in Finder",
        addressLabel: "Address",
        fingerprintLabel: "Fingerprint",
        notAvailable: "Not available",
        copyAction: "Copy",
        copiedFeedback: "Copied",
        refreshAction: "Refresh",
        thisComputer: "This computer",
        incomingAccess: "Incoming access",
        pairingCode: "Pairing code",
        allDevices: "All",
        noMatches: "No matching devices",
        resetFilter: "Clear filters",
        moreActions: "Device actions",
        copyAddress: "Copy address",
        searchPlaceholder: "Search by name, address or ID",
        favoritesSection: "Favorites",
        otherDevicesSection: "Other Devices",
        connect: "Connect",
        disconnect: "Disconnect",
        connecting: "Connecting…",
        connectedBadge: "Connected",
        pairDeviceQr: "Pair Device (QR)",
        pairButton: "Pair",
        pairWithDeviceTitle: "Pair with Device",
        pairWithCodeTab: "Pair with Code",
        manualAddTab: "Manual",
        pairWithCodeInstructions: "On the other computer, turn on Incoming access and open Pairing code. Enter its code or paste the QR link below.",
        pairingCodeFieldLabel: "Pairing Code",
        pairingCodePlaceholder: "e.g. ABCD-2345",
        optionalLabel: "optional",
        addDevice: "Add Device",
        addOrPairButton: "Add / Pair Device",
        permissions: "Permissions",
        revoke: "Revoke Access",
        wake: "Wake",
        wakePlannedTooltip: "Planned for 0.3",
        onlineStatus: "Online",
        offlineStatus: "Offline",
        pairedBadge: "Paired",
        unpairedBadge: "Discovered",
        directBadge: "Direct",
        relayedBadge: "Relayed",
        manualBadge: "Manual",
        favoriteToggleTooltip: "Toggle Favorite",
        emptyDevicesTitle: "No devices yet",
        emptyDevicesSubtitle: "Add a computer using its pairing code, or share this computer’s code to allow access.",
        revokeConfirmTitle: "Revoke device access?",
        revokeConfirmMessage: "This device will immediately lose access until paired again.",
        cancel: "Cancel",
        save: "Save",
        close: "Close",
        permissionsSheetTitle: "Device Permissions",
        permissionView: "View Screen",
        permissionViewDesc: "Allow viewing the remote desktop video stream",
        permissionControl: "Control Input",
        permissionControlDesc: "Allow mouse, keyboard, and trackpad control",
        permissionClipboard: "Clipboard Sync",
        permissionClipboardDesc: "Synchronize copied UTF-8 text between devices",
        pairingSheetTitle: "Pair a New Device",
        generateCodeButton: "Generate 5-Minute Pairing Code",
        regenerateCodeButton: "Generate New Code",
        pairingCodeLabel: "Single-use pairing code",
        expiresInPrefix: "Expires in",
        expiredLabel: "Code expired — generate a new code",
        copyCode: "Copy Code",
        copyQrUri: "Copy QR URI",
        acceptClientSectionTitle: "Authorize Connecting Client",
        acceptClientCodeField: "Pairing Code (e.g. ABCD-EFGH)",
        acceptClientNameField: "Client Name (e.g. Ubuntu Laptop)",
        acceptClientFingerprintField: "Client SHA-256 Fingerprint",
        acceptClientButton: "Authorize Client",
        pairingAcceptedBanner: "Client authorized and added to trust store",
        confirmationCodeLabel: "Confirmation code",
        hostAddressUsedLabel: "Advertised host address",
        addDeviceSheetTitle: "Add Device",
        pasteQrUriLabel: "Quick Fill from Pairing QR URI",
        pasteQrUriPlaceholder: "Paste quickmote://pair?host=... URI",
        parseQrUriButton: "Auto-Fill",
        qrParsedSuccess: "Fields populated from QR pairing URI",
        deviceNameLabel: "Device Name",
        deviceAddressLabel: "Address (IP:port)",
        deviceFingerprintLabel: "Host SHA-256 Fingerprint",
        markFavoriteToggle: "Add to Favorites",
        addDeviceSubmit: "Save Device",
        diagnosticsTitle: "System & Network Diagnostics",
        platformCardTitle: "Platform",
        encodersCardTitle: "Video Encoders",
        decodersCardTitle: "Video Decoders",
        tailscaleCardTitle: "Tailscale Mesh",
        resourcesCardTitle: "Resource Footprint",
        trustCardTitle: "Trust & Sessions",
        processRssLabel: "CLI Process RSS",
        binarySizeLabel: "Binary Size",
        pairedDevicesCountLabel: "Active Paired Devices",
        activeSessionsCountLabel: "Active sessions",
        tailscalePeersLabel: "Total Peers",
        tailscaleOnlineLabel: "Online",
        tailscaleDirectLabel: "Direct",
        tailscaleRelayedLabel: "Relayed",
        tailscaleAvailableLabel: "Connected",
        tailscaleUnavailableLabel: "Unavailable",
        localIdentityCardTitle: "Local Identity",
        storageModeLabel: "Storage Mode",
        deviceIdLabel: "Device ID",
        settingsTitle: "Preferences",
        languageLabel: "Interface Language",
        hostSectionTitle: "Incoming connections",
        hostPortLabel: "Listening Port",
        hostFpsLabel: "Target Frame Rate",
        cursorModeLabel: "Cursor Rendering",
        cursorLocal: "Local (0 ms client cursor)",
        cursorEmbedded: "Embedded in video stream",
        appInputModeLabel: "Seamless App Control",
        appInputBackground: "Background (keep Mac cursor free)",
        appInputForeground: "Full control (hover & focus, moves Mac cursor)",
        appInputModeHelp: "Background keeps your Mac cursor free while sending clicks, scroll, and typing to the app. Full control enables hover and menus by moving the Mac cursor.",
        qualityProfileLabel: "Quality Profile",
        qualityProfileAuto: "Auto (Recommended)",
        qualityProfileCoding: "Coding (Sharp text)",
        qualityProfileBalanced: "Balanced",
        qualityProfileUltraLowLatency: "Ultra-Low Latency",
        qualityProfileMaxQuality: "Max Quality",
        resolutionScaleLabel: "Resolution Scale",
        resolutionScaleAuto: "Auto",
        resolutionScaleNative: "Native (100%)",
        resolutionScale75: "75%",
        resolutionScale50: "50%",
        maxBitrateLabel: "Max Bitrate Cap (kbps)",
        maxBitrateAutoPlaceholder: "Auto",
        maxBitrateHelp: "Leave empty for automatic resolution-aware bitrate scaling.",
        clientSectionTitle: "Remote desktop",
        inputModeLabel: "Keyboard Mapping",
        inputAutoTranslate: "Auto-translate shortcuts (Cmd ↔ Ctrl)",
        inputPhysical: "Physical 1:1 keycodes",
        portableModeLabel: "Portable Ephemeral Mode",
        portableModeHelp: "Avoid persisting local identity files to disk unless Remember Pairing is checked.",
        rememberPairingLabel: "Remember Pairing in Portable Mode",
        allowLoopbackLabel: "Allow Loopback (127.0.0.1)",
        allowLoopbackHelp: "Permit connecting to or hosting on 127.0.0.1 for local testing when Tailscale is offline.",
        binariesSectionTitle: "Detected Engine Binaries",
        cliBinaryLabel: "quickmote-cli",
        viewerBinaryLabel: "QuickmoteViewer",
        binaryMissingWarning: "A required component is missing. Reinstall Quickmote from the disk image.",
        menuOpenApp: "Open Quickmote",
        menuHostStatusPrefix: "Host",
        menuAcceptIncoming: "Accept incoming connections",
        menuFavoritesHeader: "Favorites",
        menuPairedHeader: "Paired Devices",
        menuNoPairedDevices: "No paired devices",
        menuPinnedAppsHeader: "Pinned Apps",
        menuNoPinnedApps: "No pinned apps",
        menuLanguage: "Language",
        menuQuit: "Quit Quickmote",
        desktopAction: "Desktop",
        appsAction: "Apps",
        detailsAction: "Details",
        catalogPinned: "Pinned",
        catalogRunning: "Running",
        catalogRecent: "Recent",
        catalogAll: "All",
        catalogListLayout: "List",
        catalogGridLayout: "Grid",
        catalogSearchPlaceholder: "Search remote apps, hosts, or OS",
        catalogAllHosts: "All hosts",
        catalogAllOs: "All OS",
        catalogPin: "Pin",
        catalogUnpin: "Unpin",
        catalogHide: "Hide",
        catalogUnhide: "Show again",
        catalogShowHidden: "Show hidden",
        catalogHiddenBadge: "Hidden",
        catalogLaunch: "Open",
        catalogMoreActions: "App actions",
        catalogEmptyTitle: "No remote apps yet",
        catalogEmptySubtitle: "Connect a paired computer with Seamless Apps enabled, or pick an app to pin here for one-click launch.",
        catalogChooseAppPrompt: "Browse all apps",
        catalogRunningBadge: "Running",
        catalogLoadingLabel: "Loading remote apps…",
        catalogPermissionDeniedNotice: "Remote apps access is not permitted on this host. Open Permissions on the host and choose the “My Devices” or “Apps Only” preset (required for devices paired on older versions).",
        catalogOlderPeerNotice: "This host is running an older Quickmote version that does not support Seamless Apps yet. Remote Desktop still works; update Quickmote on the host to browse apps.",
        catalogUnreachableNotice: "Could not reach this host to load its app catalog. Make sure Incoming access is turned on and Tailscale is connected.",
        catalogIsolationFailedNotice: "Could not start a separate app session. Check Xvfb, Weston and D-Bus on the Linux host. The desktop was not shared.",
        catalogAppExitedNotice: "The application closed before opening a window in the separate session. Some Snap, single-instance, or system apps cannot run isolated. The desktop was not shared.",
        catalogAppExecutableMissingNotice: "The application executable was not found on the Linux host. Refresh the app list or reinstall the app. The desktop was not shared.",
        catalogWindowMissingNotice: "Could not find the app window on the Mac. Check Screen Recording permission. The desktop was not shared.",
        workspacesEmptyTitle: "No saved workspaces",
        workspacesEmptySubtitle: "Group frequently used remote apps across your computers to launch them together.",
        workspaceLaunchAll: "Open Workspace",
        workspaceTargetsCount: "targets",
        workspaceIncompleteWarning: "Some targets in this workspace are currently offline or unavailable.",
        workspaceCreate: "New Workspace",
        workspaceCreateTitle: "Create Workspace",
        workspaceEdit: "Edit",
        workspaceEditTitle: "Edit Workspace",
        workspaceDelete: "Delete",
        workspaceDeleteConfirmTitle: "Delete workspace?",
        workspaceDeleteConfirmMessage: "This saved workspace will be removed. Your remote apps will not be affected.",
        workspaceNameLabel: "Workspace Name",
        workspaceNamePlaceholder: "e.g. Coding, Design, Review",
        workspaceSelectAppsLabel: "Applications",
        workspaceSelectedCount: "selected",
        workspaceAddTo: "Add to Workspace",
        workspaceNewWithApp: "New Workspace with this app…",
        workspaceNoAppsToAdd: "No remote apps available yet. Connect an online paired host with Seamless Apps enabled.",
        workspaceHostOfflineBadge: "Host offline",
        workspaceTargetUnavailableBadge: "Unavailable",
        workspaceSave: "Save Workspace",
        workspaceCancel: "Cancel",
        presetMyDevicesTitle: "My Devices",
        presetMyDevicesDesc: "Full Desktop, Seamless Apps, input control, and clipboard sync across your own computers.",
        presetDesktopOnlyTitle: "Desktop Only",
        presetDesktopOnlyDesc: "Allow full remote desktop control without Seamless Apps window streaming.",
        presetAppsOnlyTitle: "Apps Only",
        presetAppsOnlyDesc: "Allow launching and controlling Seamless Apps without full desktop access.",
        presetSelectedAppsTitle: "Selected Apps",
        presetSelectedAppsDesc: "Restrict Seamless Apps access to an explicit allow-list of applications.",
        presetViewOnlyTitle: "View Only",
        presetViewOnlyDesc: "Allow viewing screen content only without remote keyboard, mouse, or clipboard input.",
        presetCustomTitle: "Custom",
        presetCustomDesc: "Configure individual view, control, clipboard, and app grants manually.",
        permissionPresetLabel: "Access Preset",
        missingGrantsHeader: "Additional grants required",
        allGrantsSatisfied: "All required grants are already active",
        noticeOlderPeerTitle: "Older peer version",
        noticeOlderPeerDesc: "This computer supports Remote Desktop, but needs an update for Seamless Apps.",
        noticeMissingPermissionTitle: "Permission required",
        noticeMissingPermissionDesc: "Grant the missing permissions on the host to open Seamless Apps.",
        noticeMacOs13AppsTitle: "macOS 14.2+ required for Apps host",
        noticeMacOs13AppsDesc: "Remote Desktop works on macOS 13.0+, while Seamless Apps hosting requires macOS 14.2 or newer.",
        noticeOfflineTitle: "Device offline",
        noticeOfflineDesc: "Bring this computer online on Tailscale to open Desktop or Apps.",
        noticeLimitedSessionsTitle: "Limited independent sessions",
        noticeLimitedSessionsDesc: "This host supports Seamless Apps with active-session sharing limits.",
        defaultDeviceActionLabel: "Default Device Action",
        startupTabLabel: "Startup Tab",
        cornerDwellLabel: "1s Corner Dwell Controls",
        preferredScaleModeLabel: "Preferred Window Scaling",
        gameModeLabel: "Game Mode Pointer Capture"
    )

    public static let polish = AppStrings(
        appName: "Quickmote",
        subtitle: "Szybki pulpit zdalny peer-to-peer przez Tailscale",
        tabDevices: "Urządzenia",
        tabApps: "Aplikacje",
        tabWorkspaces: "Przestrzenie",
        tabDiagnostics: "Diagnostyka",
        tabSettings: "Ustawienia",
        acceptIncomingConnections: "Akceptuj połączenia przychodzące",
        hostStopped: "Host wyłączony",
        hostStarting: "Uruchamianie hosta…",
        hostListening: "Nasłuchiwanie połączeń",
        hostClientConnected: "Klient połączony",
        hostErrorPrefix: "Błąd hosta",
        hostPairedNotice: "Sparowano nowego klienta",
        hostScreenRecordingDenied: "macOS zablokował udostępnianie ekranu tego Maca. Włącz „Nagrywanie ekranu” dla kopii Quickmote wskazanej w Finderze. Jeśli macOS o to poprosi, otwórz Quickmote ponownie. Połącz się jeszcze raz z drugiego urządzenia.",
        openPrivacySettings: "Otwórz ustawienia nagrywania ekranu",
        openAccessibilitySettings: "Otwórz ustawienia Dostępności",
        openInputMonitoringSettings: "Otwórz Monitorowanie wprowadzania",
        macPermissionsCardTitle: "Uprawnienia prywatności macOS",
        accessibilityPermissionLabel: "Dostępność (Accessibility)",
        accessibilityPermissionDesc: "Blokuje lokalne gesty macOS (Mission Control / Spaces) podczas zdalnej sesji i włącza sterowanie hostem macOS.",
        inputMonitoringPermissionLabel: "Monitorowanie wprowadzania",
        inputMonitoringPermissionDesc: "Potrzebne tylko wtedy, gdy przechwytywanie gestów nie działa po włączeniu Dostępności.",
        screenRecordingPermissionLabel: "Nagrywanie ekranu",
        screenRecordingPermissionDesc: "Wymagane przy akceptowaniu połączeń przychodzących na tym Macu.",
        permissionGrantedBadge: "Nadane",
        permissionMissingBadge: "Wymagane",
        gesturePermissionBanner: "macOS nie przyznał tej kopii Quickmote dostępu w sekcji Dostępność. Jeśli przełącznik jest już włączony, usuń stary wpis i dodaj aplikację wskazaną w Finderze.",
        gestureMonitoringBanner: "Filtr gestów nie działa. Włącz Monitorowanie wprowadzania dla tej kopii Quickmote.",
        showRunningApp: "Pokaż aplikację w Finderze",
        addressLabel: "Adres",
        fingerprintLabel: "Odcisk klucza",
        notAvailable: "Niedostępne",
        copyAction: "Kopiuj",
        copiedFeedback: "Skopiowano",
        refreshAction: "Odśwież",
        thisComputer: "Ten komputer",
        incomingAccess: "Zdalny dostęp",
        pairingCode: "Kod parowania",
        allDevices: "Wszystkie",
        noMatches: "Brak pasujących urządzeń",
        resetFilter: "Wyczyść filtry",
        moreActions: "Opcje urządzenia",
        copyAddress: "Kopiuj adres",
        searchPlaceholder: "Szukaj po nazwie, adresie lub ID",
        favoritesSection: "Ulubione",
        otherDevicesSection: "Inne urządzenia",
        connect: "Połącz",
        disconnect: "Rozłącz",
        connecting: "Łączenie…",
        connectedBadge: "Połączono",
        pairDeviceQr: "Paruj urządzenie (QR)",
        pairButton: "Paruj",
        pairWithDeviceTitle: "Paruj z urządzeniem",
        pairWithCodeTab: "Paruj kodem",
        manualAddTab: "Ręcznie",
        pairWithCodeInstructions: "Na drugim komputerze włącz Zdalny dostęp i otwórz Kod parowania. Wpisz kod lub wklej link z kodu QR.",
        pairingCodeFieldLabel: "Kod parowania",
        pairingCodePlaceholder: "np. ABCD-2345",
        optionalLabel: "opcjonalnie",
        addDevice: "Dodaj urządzenie",
        addOrPairButton: "Dodaj / Paruj urządzenie",
        permissions: "Uprawnienia",
        revoke: "Cofnij dostęp",
        wake: "Wybudź",
        wakePlannedTooltip: "Planowane w 0.3",
        onlineStatus: "Online",
        offlineStatus: "Offline",
        pairedBadge: "Sparowane",
        unpairedBadge: "Wykryte",
        directBadge: "Bezpośrednie",
        relayedBadge: "Przez przekaźnik",
        manualBadge: "Ręczne",
        favoriteToggleTooltip: "Przełącz ulubione",
        emptyDevicesTitle: "Brak urządzeń",
        emptyDevicesSubtitle: "Dodaj komputer za pomocą jego kodu parowania lub udostępnij kod tego komputera, aby zezwolić na dostęp.",
        revokeConfirmTitle: "Cofnąć dostęp urządzenia?",
        revokeConfirmMessage: "To urządzenie natychmiast straci dostęp do czasu ponownego parowania.",
        cancel: "Anuluj",
        save: "Zapisz",
        close: "Zamknij",
        permissionsSheetTitle: "Uprawnienia urządzenia",
        permissionView: "Podgląd ekranu",
        permissionViewDesc: "Zezwól na wyświetlanie strumienia pulpitu zdalnego",
        permissionControl: "Sterowanie wejściem",
        permissionControlDesc: "Zezwól na sterowanie myszą, klawiaturą i gładzikiem",
        permissionClipboard: "Synchronizacja schowka",
        permissionClipboardDesc: "Synchronizuj skopiowany tekst UTF-8 między urządzeniami",
        pairingSheetTitle: "Paruj nowe urządzenie",
        generateCodeButton: "Wygeneruj 5-minutowy kod parowania",
        regenerateCodeButton: "Wygeneruj nowy kod",
        pairingCodeLabel: "Jednorazowy kod parowania",
        expiresInPrefix: "Wygasa za",
        expiredLabel: "Kod wygasł — wygeneruj nowy kod",
        copyCode: "Kopiuj kod",
        copyQrUri: "Kopiuj URI QR",
        acceptClientSectionTitle: "Autoryzuj łączącego się klienta",
        acceptClientCodeField: "Kod parowania (np. ABCD-EFGH)",
        acceptClientNameField: "Nazwa klienta (np. Laptop Ubuntu)",
        acceptClientFingerprintField: "Odcisk SHA-256 klienta",
        acceptClientButton: "Autoryzuj klienta",
        pairingAcceptedBanner: "Klient został autoryzowany i dodany do zaufanych",
        confirmationCodeLabel: "Kod potwierdzenia",
        hostAddressUsedLabel: "Rozgłaszany adres hosta",
        addDeviceSheetTitle: "Dodaj urządzenie",
        pasteQrUriLabel: "Szybkie uzupełnienie z URI parowania QR",
        pasteQrUriPlaceholder: "Wklej URI quickmote://pair?host=...",
        parseQrUriButton: "Uzupełnij",
        qrParsedSuccess: "Pola uzupełnione na podstawie URI parowania QR",
        deviceNameLabel: "Nazwa urządzenia",
        deviceAddressLabel: "Adres (IP:port)",
        deviceFingerprintLabel: "Odcisk SHA-256 hosta",
        markFavoriteToggle: "Dodaj do ulubionych",
        addDeviceSubmit: "Zapisz urządzenie",
        diagnosticsTitle: "Diagnostyka systemu i sieci",
        platformCardTitle: "Platforma",
        encodersCardTitle: "Enkodery wideo",
        decodersCardTitle: "Dekodery wideo",
        tailscaleCardTitle: "Sieć Tailscale",
        resourcesCardTitle: "Zużycie zasobów",
        trustCardTitle: "Zaufanie i sesje",
        processRssLabel: "Pamięć RSS CLI",
        binarySizeLabel: "Rozmiar binarki",
        pairedDevicesCountLabel: "Aktywne sparowane urządzenia",
        activeSessionsCountLabel: "Aktywne sesje",
        tailscalePeersLabel: "Wszystkie węzły",
        tailscaleOnlineLabel: "Online",
        tailscaleDirectLabel: "Bezpośrednie",
        tailscaleRelayedLabel: "Przekaźnik",
        tailscaleAvailableLabel: "Połączono",
        tailscaleUnavailableLabel: "Niedostępne",
        localIdentityCardTitle: "Lokalna tożsamość",
        storageModeLabel: "Tryb zapisu",
        deviceIdLabel: "ID urządzenia",
        settingsTitle: "Preferencje",
        languageLabel: "Język interfejsu",
        hostSectionTitle: "Połączenia przychodzące",
        hostPortLabel: "Port nasłuchiwania",
        hostFpsLabel: "Docelowe FPS",
        cursorModeLabel: "Renderowanie kursora",
        cursorLocal: "Lokalny (kursor klienta 0 ms)",
        cursorEmbedded: "Osadzony w strumieniu wideo",
        appInputModeLabel: "Sterowanie aplikacją (Apps)",
        appInputBackground: "W tle (nie przejmuj kursora Maca)",
        appInputForeground: "Pełne sterowanie (hover i focus, rusza kursorem Maca)",
        appInputModeHelp: "Tryb w tle zostawia kursor Maca wolny i wysyła kliknięcia, scroll oraz pisanie do okna. Pełne sterowanie włącza hover i menu kosztem przesuwania kursora Maca.",
        qualityProfileLabel: "Profil jakości",
        qualityProfileAuto: "Automatyczny (zalecany)",
        qualityProfileCoding: "Kodowanie (ostry tekst)",
        qualityProfileBalanced: "Zrównoważony",
        qualityProfileUltraLowLatency: "Ultraniskie opóźnienie",
        qualityProfileMaxQuality: "Maksymalna jakość",
        resolutionScaleLabel: "Skalowanie rozdzielczości",
        resolutionScaleAuto: "Automatyczne",
        resolutionScaleNative: "Natywna (100%)",
        resolutionScale75: "75%",
        resolutionScale50: "50%",
        maxBitrateLabel: "Limit przepływności (kbps)",
        maxBitrateAutoPlaceholder: "Auto",
        maxBitrateHelp: "Pozostaw puste dla automatycznego skalowania przepływności do rozdzielczości.",
        clientSectionTitle: "Pulpit zdalny",
        inputModeLabel: "Mapowanie klawiatury",
        inputAutoTranslate: "Automatyczne skróty (Cmd ↔ Ctrl)",
        inputPhysical: "Fizyczne kody klawiszy 1:1",
        portableModeLabel: "Tryb przenośny (efemeryczny)",
        portableModeHelp: "Nie zapisuj plików tożsamości na dysku, chyba że zaznaczono Zapamiętaj parowanie.",
        rememberPairingLabel: "Zapamiętaj parowanie w trybie przenośnym",
        allowLoopbackLabel: "Zezwól na loopback (127.0.0.1)",
        allowLoopbackHelp: "Pozwala na łączenie i hostowanie na 127.0.0.1 do testów lokalnych bez Tailscale.",
        binariesSectionTitle: "Wykryte pliki binarne silnika",
        cliBinaryLabel: "quickmote-cli",
        viewerBinaryLabel: "QuickmoteViewer",
        binaryMissingWarning: "Brakuje wymaganego składnika. Zainstaluj Quickmote ponownie z obrazu dysku.",
        menuOpenApp: "Otwórz Quickmote",
        menuHostStatusPrefix: "Host",
        menuAcceptIncoming: "Akceptuj połączenia przychodzące",
        menuFavoritesHeader: "Ulubione",
        menuPairedHeader: "Sparowane urządzenia",
        menuNoPairedDevices: "Brak sparowanych urządzeń",
        menuPinnedAppsHeader: "Przypięte aplikacje",
        menuNoPinnedApps: "Brak przypiętych aplikacji",
        menuLanguage: "Język",
        menuQuit: "Zakończ Quickmote",
        desktopAction: "Pulpit",
        appsAction: "Aplikacje",
        detailsAction: "Szczegóły",
        catalogPinned: "Przypięte",
        catalogRunning: "Uruchomione",
        catalogRecent: "Ostatnie",
        catalogAll: "Wszystkie",
        catalogListLayout: "Lista",
        catalogGridLayout: "Siatka",
        catalogSearchPlaceholder: "Szukaj zdalnych aplikacji, hostów lub systemu",
        catalogAllHosts: "Wszystkie hosty",
        catalogAllOs: "Wszystkie systemy",
        catalogPin: "Przypnij",
        catalogUnpin: "Odepnij",
        catalogHide: "Ukryj",
        catalogUnhide: "Pokaż ponownie",
        catalogShowHidden: "Pokaż ukryte",
        catalogHiddenBadge: "Ukryta",
        catalogLaunch: "Otwórz",
        catalogMoreActions: "Opcje aplikacji",
        catalogEmptyTitle: "Brak zdalnych aplikacji",
        catalogEmptySubtitle: "Połącz sparowany komputer z włączonymi Zdalnymi Aplikacjami lub przypnij aplikacje do szybkiego uruchamiania.",
        catalogChooseAppPrompt: "Przeglądaj wszystkie aplikacje",
        catalogRunningBadge: "Działa",
        catalogLoadingLabel: "Wczytywanie zdalnych aplikacji…",
        catalogPermissionDeniedNotice: "Ten host nie zezwala na dostęp do Zdalnych Aplikacji. Otwórz Uprawnienia na hoście i wybierz profil „Moje urządzenia” lub „Tylko aplikacje” (wymagane dla urządzeń sparowanych w starszej wersji).",
        catalogOlderPeerNotice: "Ten host używa starszej wersji Quickmote bez obsługi Zdalnych Aplikacji. Pulpit Zdalny nadal działa; zaktualizuj Quickmote na hoście, aby przeglądać aplikacje.",
        catalogUnreachableNotice: "Nie udało się połączyć z tym hostem, aby pobrać katalog aplikacji. Upewnij się, że Zdalny dostęp jest włączony, a Tailscale działa.",
        catalogIsolationFailedNotice: "Nie udało się uruchomić osobnej sesji aplikacji. Sprawdź Xvfb, Weston i D-Bus na komputerze z Linuksem. Pulpit nie został udostępniony.",
        catalogAppExitedNotice: "Aplikacja zamknęła się przed otwarciem okna w osobnej sesji. Część aplikacji systemowych, Snap lub jednokopiowych nie obsługuje izolacji. Pulpit nie został udostępniony.",
        catalogAppExecutableMissingNotice: "Nie znaleziono pliku wykonywalnego aplikacji na komputerze z Linuksem. Odśwież listę aplikacji lub zainstaluj aplikację ponownie. Pulpit nie został udostępniony.",
        catalogWindowMissingNotice: "Nie znaleziono okna aplikacji na Macu. Sprawdź uprawnienia do nagrywania ekranu. Pulpit nie został udostępniony.",
        workspacesEmptyTitle: "Brak zapisanych przestrzeni",
        workspacesEmptySubtitle: "Grupuj często używane zdalne aplikacje z różnych komputerów, aby uruchamiać je razem.",
        workspaceLaunchAll: "Otwórz przestrzeń",
        workspaceTargetsCount: "elementów",
        workspaceIncompleteWarning: "Część celów w tej przestrzeni jest obecnie offline lub niedostępna.",
        workspaceCreate: "Nowa przestrzeń",
        workspaceCreateTitle: "Utwórz przestrzeń",
        workspaceEdit: "Edytuj",
        workspaceEditTitle: "Edytuj przestrzeń",
        workspaceDelete: "Usuń",
        workspaceDeleteConfirmTitle: "Usunąć przestrzeń?",
        workspaceDeleteConfirmMessage: "Zapisana przestrzeń zostanie usunięta. Zdalne aplikacje nie zostaną zmienione.",
        workspaceNameLabel: "Nazwa przestrzeni",
        workspaceNamePlaceholder: "np. Programowanie, Projekt, Przegląd",
        workspaceSelectAppsLabel: "Aplikacje",
        workspaceSelectedCount: "wybrano",
        workspaceAddTo: "Dodaj do przestrzeni",
        workspaceNewWithApp: "Nowa przestrzeń z tą aplikacją…",
        workspaceNoAppsToAdd: "Brak dostępnych zdalnych aplikacji. Połącz sparowany komputer online z włączonymi Zdalnymi Aplikacjami.",
        workspaceHostOfflineBadge: "Komputer offline",
        workspaceTargetUnavailableBadge: "Niedostępna",
        workspaceSave: "Zapisz przestrzeń",
        workspaceCancel: "Anuluj",
        presetMyDevicesTitle: "Moje urządzenia",
        presetMyDevicesDesc: "Pełny pulpit, Zdalne Aplikacje, sterowanie wejściem i synchronizacja schowka na własnych komputerach.",
        presetDesktopOnlyTitle: "Tylko pulpit",
        presetDesktopOnlyDesc: "Pełny dostęp do pulpitu zdalnego bez strumieniowania pojedynczych okien aplikacji.",
        presetAppsOnlyTitle: "Tylko aplikacje",
        presetAppsOnlyDesc: "Uruchamianie i sterowanie Zdalnymi Aplikacjami bez dostępu do całego pulpitu.",
        presetSelectedAppsTitle: "Wybrane aplikacje",
        presetSelectedAppsDesc: "Ogranicz dostęp Zdalnych Aplikacji wyłącznie do wskazanej listy programów.",
        presetViewOnlyTitle: "Tylko podgląd",
        presetViewOnlyDesc: "Wyłącznie podgląd ekranu bez sterowania myszą, klawiaturą i schowkiem.",
        presetCustomTitle: "Własne",
        presetCustomDesc: "Ręcznie skonfiguruj poszczególne uprawnienia podglądu, sterowania, schowka i aplikacji.",
        permissionPresetLabel: "Profil dostępu",
        missingGrantsHeader: "Wymagane dodatkowe uprawnienia",
        allGrantsSatisfied: "Wszystkie wymagane uprawnienia są już aktywne",
        noticeOlderPeerTitle: "Starsza wersja hosta",
        noticeOlderPeerDesc: "Ten komputer obsługuje Pulpit Zdalny, ale wymaga aktualizacji dla Zdalnych Aplikacji.",
        noticeMissingPermissionTitle: "Wymagane uprawnienia",
        noticeMissingPermissionDesc: "Nadaj brakujące uprawnienia na hoście, aby otwierać Zdalne Aplikacje.",
        noticeMacOs13AppsTitle: "Host Aplikacji wymaga macOS 14.2+",
        noticeMacOs13AppsDesc: "Pulpit Zdalny działa na macOS 13.0+, natomiast udostępnianie Zdalnych Aplikacji wymaga macOS 14.2 lub nowszego.",
        noticeOfflineTitle: "Urządzenie offline",
        noticeOfflineDesc: "Połącz ten komputer z siecią Tailscale, aby otworzyć Pulpit lub Aplikacje.",
        noticeLimitedSessionsTitle: "Ograniczone sesje niezależne",
        noticeLimitedSessionsDesc: "Ten host obsługuje Zdalne Aplikacje z ograniczeniem niezależnych sesji.",
        defaultDeviceActionLabel: "Domyślna akcja urządzenia",
        startupTabLabel: "Karta startowa",
        cornerDwellLabel: "Sterowanie w rogu (1 s)",
        preferredScaleModeLabel: "Preferowane skalowanie okien",
        gameModeLabel: "Tryb gry (przechwytywanie kursora)"
    )
}
