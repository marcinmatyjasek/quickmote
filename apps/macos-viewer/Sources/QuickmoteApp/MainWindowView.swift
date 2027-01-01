import AppKit
import QuickmoteAppCore
import QuickmoteDesktop
import SwiftUI

enum AppTab: String, CaseIterable, Identifiable {
    case devices
    case apps
    case workspaces
    case diagnostics
    case settings

    var id: String { rawValue }
}

/// Primary native macOS desktop dashboard for Quickmote.
struct MainWindowView: View {
    @ObservedObject var store: QuickmoteStore

    @State private var selectedTab: AppTab = .devices
    @State private var searchQuery: String = ""
    @State private var onlineOnly = false
    @FocusState private var searching: Bool
    @State private var showPairingSheet: Bool = false
    @State private var confirmSharing = false
    @State private var showAddDeviceSheet: Bool = false
    @State private var pairingTargetDevice: DeviceEntry?
    @State private var editingPermissionsDevice: DeviceEntry?
    @State private var detailsDevice: DeviceEntry?
    @State private var pendingRevokeDevice: DeviceEntry?
    @State private var workspaceEditorRequest: WorkspaceEditorRequest?
    @State private var pendingDeleteWorkspace: WorkspaceSummary?
    @State private var copiedField: String?

    // Apps catalog state
    @State private var catalogView: CatalogViewFilter = .pinned
    @State private var catalogLayout: CatalogLayoutMode = .list
    @State private var catalogSearch: String = ""
    @State private var catalogHostFilter: String = ""
    @State private var catalogOsFilter: String = ""
    @State private var catalogShowHidden: Bool = false
    @State private var didPickInitialCatalogView: Bool = false
    @State private var previousCatalogCount: Int = 0

    private var s: AppStrings { store.strings }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
            Desktop.line.frame(width: 1)
            VStack(spacing: 0) {
                notices
                pageHeader
                switch selectedTab {
                case .devices: devicesPane
                case .apps: appsCatalogPane
                case .workspaces: workspacesPane
                case .diagnostics: DiagnosticsView(store: store)
                case .settings: SettingsView(store: store)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
        .background(Desktop.canvas)
        .foregroundStyle(Desktop.ink)
        .tint(Desktop.primary)
        .frame(minWidth: 860, minHeight: 600)
        .onChange(of: selectedTab) { newTab in
            if newTab == .apps {
                store.refreshCatalog(targetDeviceId: catalogHostFilter.isEmpty ? nil : catalogHostFilter)
            } else if newTab == .workspaces && store.catalogApps.isEmpty && !store.isLoadingCatalog {
                store.refreshCatalog()
            }
        }
        .onChange(of: store.devices.count) { newCount in
            if (selectedTab == .apps || selectedTab == .workspaces)
                && newCount > 0 && store.catalogApps.isEmpty && !store.isLoadingCatalog
            {
                let targetId = selectedTab == .apps && !catalogHostFilter.isEmpty ? catalogHostFilter : nil
                store.refreshCatalog(targetDeviceId: targetId)
            }
        }
        .alert(store.setup.share, isPresented: $confirmSharing) {
            Button(s.cancel, role: .cancel) {}
            Button(store.setup.invite) {
                store.pairedPeer = nil
                store.setHostEnabled(true)
                showPairingSheet = true
            }
        } message: { Text(store.setup.consent) }
        .sheet(isPresented: $showPairingSheet) {
            PairingSheetView(store: store)
        }
        .sheet(isPresented: $showAddDeviceSheet) {
            AddDeviceSheetView(store: store)
        }
        .sheet(item: $pairingTargetDevice) { device in
            AddDeviceSheetView(store: store, prefillDevice: device)
        }
        .sheet(item: $editingPermissionsDevice) { device in
            PermissionsSheetView(store: store, device: device)
        }
        .sheet(item: $detailsDevice) { device in
            deviceDetailsSheet(device)
        }
        .sheet(item: $workspaceEditorRequest) { request in
            WorkspaceEditorSheet(store: store, request: request)
        }
        .alert(
            s.workspaceDeleteConfirmTitle,
            isPresented: Binding(
                get: { pendingDeleteWorkspace != nil },
                set: { if !$0 { pendingDeleteWorkspace = nil } }
            ),
            presenting: pendingDeleteWorkspace
        ) { workspace in
            Button(s.cancel, role: .cancel) {
                pendingDeleteWorkspace = nil
            }
            Button(s.workspaceDelete, role: .destructive) {
                store.deleteWorkspace(id: workspace.workspaceId)
                pendingDeleteWorkspace = nil
            }
        } message: { workspace in
            Text("\(workspace.name): \(s.workspaceDeleteConfirmMessage)")
        }
        .alert(
            s.revokeConfirmTitle,
            isPresented: Binding(
                get: { pendingRevokeDevice != nil },
                set: { if !$0 { pendingRevokeDevice = nil } }
            ),
            presenting: pendingRevokeDevice
        ) { device in
            Button(s.cancel, role: .cancel) {
                pendingRevokeDevice = nil
            }
            Button(s.revoke, role: .destructive) {
                store.revoke(deviceId: device.deviceId)
                pendingRevokeDevice = nil
            }
        } message: { device in
            Text("\(device.name): \(s.revokeConfirmMessage)")
        }
    }

    @ViewBuilder
    private var notices: some View {
        if let error = store.errorMessage {
            bannerView(text: error, isWarning: false) {
                store.errorMessage = nil
            }
        } else if let notice = store.hostNotice {
            switch notice {
            case .screenRecordingDenied:
                permissionBannerView(
                    text: s.hostScreenRecordingDenied,
                    label: s.openPrivacySettings,
                    icon: "display",
                    openSettings: store.openScreenRecordingSettings
                ) {
                    store.hostNotice = nil
                }
            case .message(let text):
                bannerView(text: text, isWarning: true) {
                    store.hostNotice = nil
                }
            }
        } else if let missing = store.missingGesturePermission, store.dismissedGesturePermission != missing {
            let accessibility = missing == .accessibility
            permissionBannerView(
                text: accessibility ? s.gesturePermissionBanner : s.gestureMonitoringBanner,
                label: accessibility ? s.openAccessibilitySettings : s.openInputMonitoringSettings,
                icon: accessibility ? "figure.stand" : "keyboard",
                openSettings: accessibility ? store.requestAccessibilityPermission : store.requestInputMonitoringPermission
            ) {
                store.dismissedGesturePermission = missing
            }
        }
    }

    private var hostStatusColor: Color {
        switch store.hostState {
        case .stopped: return .gray
        case .starting: return .orange
        case .listening: return Desktop.dot
        case .clientConnected: return .blue
        case .error: return .red
        }
    }

    private var hostStatusSubtitle: String {
        switch store.hostState {
        case .stopped: return s.hostStopped
        case .starting: return s.hostStarting
        case .listening: return s.hostListening
        case .clientConnected: return s.hostClientConnected
        case .error(let msg): return "\(s.hostErrorPrefix): \(msg)"
        }
    }

    private func permissionBannerView(
        text: String,
        label: String,
        icon: String,
        openSettings: @escaping () -> Void,
        onDismiss: @escaping () -> Void
    ) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: icon)
                .foregroundColor(.orange)
                .padding(.top, 2)

            VStack(alignment: .leading, spacing: 6) {
                Text(text)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)

                HStack(spacing: 8) {
                    Button(action: openSettings) {
                        Label(label, systemImage: icon)
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.orange)
                    .controlSize(.small)

                    Button {
                        NSWorkspace.shared.activateFileViewerSelecting([Bundle.main.bundleURL])
                    } label: {
                        Label(s.showRunningApp, systemImage: "folder")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }

            Spacer(minLength: 8)
            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.caption)
            }
            .buttonStyle(.plain)
            .padding(.top, 2)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color.orange.opacity(0.12))
    }

    private func bannerView(text: String, isWarning: Bool, onDismiss: @escaping () -> Void) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: isWarning ? "exclamationmark.triangle.fill" : "xmark.octagon.fill")
                .foregroundColor(isWarning ? .orange : .red)
                .padding(.top, 2)

            Text(text)
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)

            Spacer(minLength: 8)
            Button {
                onDismiss()
            } label: {
                Image(systemName: "xmark")
                    .font(.caption)
            }
            .buttonStyle(.plain)
            .padding(.top, 2)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background((isWarning ? Color.orange : Color.red).opacity(0.12))
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 10) {
                Image(nsImage: Artwork.logo).resizable().frame(width: 34, height: 34)
                Text(s.appName).font(.system(size: 20, weight: .bold))
            }
            .padding(.leading, 9)
            .padding(.bottom, 24)

            navigation(.devices, s.tabDevices, "desktopcomputer")
            navigation(.apps, s.tabApps, "square.grid.2x2")
            navigation(.workspaces, s.tabWorkspaces, "rectangle.3.group")
            navigation(.diagnostics, s.tabDiagnostics, "waveform.path.ecg")
            navigation(.settings, s.tabSettings, "gearshape")
            Spacer(minLength: 12)
            hostPanel
            HStack(spacing: 6) {
                let ts = store.status?.tailscale
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Circle().fill(ts?.available == true ? Desktop.dot : Desktop.muted)
                            .frame(width: 7, height: 7)
                        Text("Tailscale").font(.system(size: 13, weight: .semibold))
                    }
                    Text(ts?.available == true
                         ? "\(ts?.onlinePeers ?? 0) / \(ts?.peerCount ?? 0) \(s.onlineStatus.lowercased())"
                         : s.tailscaleUnavailableLabel)
                        .font(.system(size: 12)).foregroundStyle(Desktop.muted)
                }
                Spacer(minLength: 0)
                DesktopChoice(labels: ["EN", "PL"], selection: store.settings.language == .en ? 0 : 1) {
                    store.settings.language = $0 == 0 ? .en : .pl
                }
                .frame(width: 84, height: 30)
            }
            .padding(.horizontal, 6)
            .padding(.top, 16)
        }
        .padding(.horizontal, 14)
        .padding(.top, 26)
        .padding(.bottom, 22)
        .frame(width: 224)
        .background(Desktop.sidebar)
    }

    private func navigation(_ tab: AppTab, _ title: String, _ symbol: String) -> some View {
        let selected = selectedTab == tab
        return Button { selectedTab = tab } label: {
            HStack(spacing: 11) {
                Image(systemName: symbol).font(.system(size: 16)).frame(width: 20)
                Text(title).font(.system(size: 14, weight: selected ? .semibold : .medium))
                Spacer()
                if tab == .devices {
                    Text("\(store.devices.count)")
                        .font(.system(size: 12, weight: .semibold))
                        .monospacedDigit()
                } else if tab == .apps {
                    let count = CatalogFilterEngine.filter(store.catalogApps, query: CatalogQuery(view: .all)).count
                    if count > 0 {
                        Text("\(count)")
                            .font(.system(size: 12, weight: .semibold))
                            .monospacedDigit()
                    }
                } else if tab == .workspaces {
                    if !store.workspaces.isEmpty {
                        Text("\(store.workspaces.count)")
                            .font(.system(size: 12, weight: .semibold))
                            .monospacedDigit()
                    }
                }
            }
            .padding(.horizontal, 12)
            .frame(height: 40)
            .foregroundStyle(selected ? Desktop.accent : Desktop.muted)
            .background(selected ? Desktop.selected : .clear, in: RoundedRectangle(cornerRadius: 9))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var hostPanel: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(s.thisComputer).font(.system(size: 14, weight: .semibold))
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Text(s.incomingAccess).font(.system(size: 13))
                    Spacer(minLength: 0)
                    Toggle(s.incomingAccess, isOn: Binding(
                        get: { store.hostState.isRunning },
                        set: { store.setHostEnabled($0) }
                    ))
                    .labelsHidden()
                    .toggleStyle(.switch).controlSize(.small)
                    .help(s.acceptIncomingConnections)
                }
                HStack(spacing: 6) {
                    Circle().fill(hostStatusColor).frame(width: 7, height: 7)
                    Text(hostStatusSubtitle).lineLimit(1).help(hostStatusSubtitle)
                }
                .font(.system(size: 12)).foregroundStyle(Desktop.muted)
            }
            Desktop.line.frame(height: 1)
            if let address = store.hostState.listeningAddress ?? store.effectiveBindIp.map({ "\($0):\(store.settings.hostPort)" }) {
                copyRow(s.addressLabel, address, address)
            }
            if let fp = store.hostState.fingerprint ?? store.status?.fingerprint, !fp.isEmpty {
                copyRow(s.fingerprintLabel, s.fingerprintLabel, fp)
            }
            Button { confirmSharing = true } label: {
                Label(s.pairingCode, systemImage: "qrcode")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(DesktopButton(.secondary))
        }
        .disabled(store.guest)
        .padding(14)
        .desktopPanel()
    }

    private func copyRow(_ label: String, _ text: String, _ value: String) -> some View {
        Button {
            store.copyToPasteboard(value)
            copiedField = label
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                if copiedField == label { copiedField = nil }
            }
        } label: {
            HStack {
                Text(copiedField == label ? s.copiedFeedback : text)
                    .lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 4)
                Image(systemName: copiedField == label ? "checkmark" : "doc.on.doc")
            }
            .font(.system(size: 12))
            .foregroundStyle(copiedField == label ? Desktop.green : Desktop.muted)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(s.copyAction) \(label)")
        .help("\(s.copyAction) · \(value)")
    }

    private var pageTitle: String {
        switch selectedTab {
        case .devices: return s.tabDevices
        case .apps: return s.tabApps
        case .workspaces: return s.tabWorkspaces
        case .diagnostics: return s.tabDiagnostics
        case .settings: return s.tabSettings
        }
    }

    private var pageHeader: some View {
        HStack(spacing: 12) {
            Text(pageTitle)
                .font(.system(size: 26, weight: .bold))
            Spacer()
            if selectedTab != .settings {
                let busy = store.isRefreshing || ((selectedTab == .apps || selectedTab == .workspaces) && store.isLoadingCatalog)
                Button {
                    if selectedTab == .apps {
                        store.refreshAll(
                            alsoRefreshCatalog: true,
                            catalogTargetDeviceId: catalogHostFilter.isEmpty ? nil : catalogHostFilter
                        )
                    } else if selectedTab == .workspaces {
                        store.refreshAll(alsoRefreshCatalog: true)
                    } else {
                        store.refreshAll()
                    }
                } label: {
                    if busy {
                        ProgressView().controlSize(.small).frame(width: 32)
                    } else {
                        Image(systemName: "arrow.clockwise").font(.system(size: 16)).frame(width: 32)
                    }
                }
                .buttonStyle(DesktopButton(.icon))
                .disabled(busy)
                .keyboardShortcut("r")
                .accessibilityLabel(s.refreshAction)
                .help(s.refreshAction)
            }
            if selectedTab == .devices {
                Button { showAddDeviceSheet = true } label: {
                    Label(s.addDevice, systemImage: "plus")
                }
                .buttonStyle(DesktopButton(.primary))
                .keyboardShortcut("n")
            } else if selectedTab == .workspaces {
                Button { workspaceEditorRequest = .createNew } label: {
                    Label(s.workspaceCreate, systemImage: "plus")
                }
                .buttonStyle(DesktopButton(.primary))
                .keyboardShortcut("n")
            }
        }
        .padding(.horizontal, 28)
        .padding(.top, 26)
        .padding(.bottom, 20)
    }

    @ViewBuilder private var setupActions: some View {
        let copy = store.setup
        let network = store.status?.tailscale
        if store.needsSetup || (network?.available == false && !store.settings.allowLoopback) {
            VStack(alignment: .leading, spacing: 9) {
                Text(store.needsSetup ? copy.welcome : copy.networkStart).font(.headline)
                Text(copy.intro).font(.callout).foregroundStyle(Desktop.muted)
                HStack {
                    if let network, !network.available && !store.settings.allowLoopback {
                        if network.status == "needs_approval" {
                            Text(copy.networkHelp(network.status))
                        } else {
                            Button(copy.networkHelp(network.status)) {
                                let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "io.tailscale.ipn.macos")
                                    ?? URL(fileURLWithPath: "/Applications/Tailscale.app")
                                if !NSWorkspace.shared.open(url) {
                                    NSWorkspace.shared.open(URL(string: "https://tailscale.com/download")!)
                                }
                            }.buttonStyle(DesktopButton(.primary))
                        }
                        Button(copy.retry) { store.refreshAll() }.buttonStyle(DesktopButton(.secondary))
                    } else {
                        Button(copy.join) { showAddDeviceSheet = true }.buttonStyle(DesktopButton(.primary))
                        if !store.guest {
                            Button(copy.share) { confirmSharing = true }.buttonStyle(DesktopButton(.secondary))
                        }
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading).padding(14).desktopPanel()
            .padding(.horizontal, 28).padding(.bottom, 14)
        }
    }

    private var devicesPane: some View {
        let groups = DeviceGroups(devices: store.devices, query: searchQuery,
                                  onlineOnly: onlineOnly, sessions: store.activeSessionIds)
        return VStack(spacing: 0) {
            setupActions
            HStack(spacing: 12) {
                HStack(spacing: 9) {
                    Image(systemName: "magnifyingglass").foregroundStyle(Desktop.muted)
                    TextField(s.searchPlaceholder, text: $searchQuery,
                              prompt: Text(s.searchPlaceholder).foregroundColor(Desktop.muted))
                        .textFieldStyle(.plain)
                        .focused($searching)
                        .onExitCommand { searchQuery = "" }
                    if !searchQuery.isEmpty {
                        Button { searchQuery = "" } label: {
                            Image(systemName: "xmark.circle.fill").foregroundStyle(Desktop.muted)
                        }
                        .buttonStyle(.plain).accessibilityLabel(s.resetFilter)
                    }
                }
                .font(.system(size: 14))
                .padding(.horizontal, 12)
                .frame(height: 38)
                .desktopPanel(radius: 9, border: searching ? Desktop.accent : Desktop.line)
                DesktopChoice(labels: [s.allDevices, s.onlineStatus], selection: onlineOnly ? 1 : 0) {
                    onlineOnly = $0 == 1
                }
                .frame(width: store.settings.language == .pl ? 172 : 144, height: 38)
            }
            .padding(.horizontal, 28)

            if groups.favorites.isEmpty && groups.others.isEmpty {
                emptyView(filtering: groups.filtering)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 24) {
                        deviceSection(s.favoritesSection, groups.favorites)
                        deviceSection(s.otherDevicesSection, groups.others)
                    }
                    .padding(.horizontal, 28)
                    .padding(.vertical, 24)
                }
            }
        }
    }

    @ViewBuilder
    private func deviceSection(_ title: String, _ items: [DeviceEntry]) -> some View {
        if let first = items.first {
            VStack(alignment: .leading, spacing: 10) {
                Text(title).font(.system(size: 15, weight: .semibold))
                VStack(spacing: 0) {
                    ForEach(items) { device in
                        if device.id != first.id { Desktop.line.frame(height: 1) }
                        DeviceRowView(
                            device: device, isConnected: store.isConnected(deviceId: device.id),
                            waiting: store.waiting[device.id]?.label(store.setup),
                            networkOnly: store.setup.networkOnly,
                            capabilityNotice: store.capabilityNotice(for: device),
                            s: s,
                            onConnect: { store.connect(to: device) },
                            onDisconnect: { store.disconnect(deviceId: device.id) },
                            onOpenApps: {
                                catalogHostFilter = device.deviceId
                                catalogView = CatalogFilterEngine.recommendedInitialView(
                                    for: store.catalogApps.filter { $0.hostDeviceId == device.deviceId }
                                )
                                selectedTab = .apps
                                store.refreshCatalog(targetDeviceId: device.deviceId)
                            },
                            onShowDetails: { detailsDevice = device },
                            onPair: { pairingTargetDevice = device },
                            onToggleFavorite: { store.toggleFavorite(device: device) },
                            onCopy: { store.copyToPasteboard($0) },
                            onEditPermissions: { editingPermissionsDevice = device },
                            onRevoke: { pendingRevokeDevice = device }
                        )
                    }
                }
                .desktopPanel()
            }
        }
    }

    private func emptyView(filtering: Bool) -> some View {
        VStack(spacing: 12) {
            if filtering {
                Image(systemName: "magnifyingglass").font(.system(size: 32)).foregroundStyle(Desktop.muted)
                Text(s.noMatches).font(.title2.bold())
                Button(s.resetFilter) { searchQuery = ""; onlineOnly = false }
                    .buttonStyle(DesktopButton(.secondary))
            } else if store.isRefreshing {
                ProgressView()
            } else {
                Image(nsImage: Artwork.pairing).resizable().frame(width: 264, height: 120)
                Text(s.emptyDevicesTitle).font(.system(size: 20, weight: .bold))
                Text(s.emptyDevicesSubtitle)
                    .font(.system(size: 14)).foregroundStyle(Desktop.muted)
                    .multilineTextAlignment(.center).frame(maxWidth: 380)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Apps Catalog Pane

    private var appsCatalogPane: some View {
        let query = CatalogQuery(
            view: catalogView,
            searchText: catalogSearch,
            hostDeviceId: catalogHostFilter.isEmpty ? nil : catalogHostFilter,
            osKind: catalogOsFilter.isEmpty ? nil : catalogOsFilter,
            includeHidden: catalogShowHidden
        )
        let filteredApps = CatalogFilterEngine.filter(store.catalogApps, query: query)
        let hiddenCount = store.catalogApps.filter { $0.isAccessible && $0.hidden }.count
        let uniqueHosts = Array(Set(store.catalogApps.map { "\($0.hostDeviceId)||\($0.hostName)" })).sorted()
        let uniqueOs = Array(Set(store.catalogApps.map(\.osKind))).sorted()
        let hostOptions: [(value: String, label: String)] = [(value: "", label: s.catalogAllHosts)] + uniqueHosts.compactMap { compound in
            let parts = compound.components(separatedBy: "||")
            guard parts.count == 2 else { return nil }
            return (value: parts[0], label: parts[1])
        }
        let osOptions: [(value: String, label: String)] = [(value: "", label: s.catalogAllOs)] + uniqueOs.map { os in
            (value: os, label: os.capitalized)
        }
        let visibleNotices: [(deviceId: String, deviceName: String, message: String)] = store.catalogNoticesByDeviceId
            .filter { catalogHostFilter.isEmpty || $0.key == catalogHostFilter }
            .sorted { $0.key < $1.key }
            .map { deviceId, message in
                let name = store.devices.first(where: { $0.deviceId == deviceId })?.name ?? deviceId
                return (deviceId: deviceId, deviceName: name, message: message)
            }

        return VStack(spacing: 14) {
            // Sub-view tabs (Pinned / Running / Recent / All) + List/Grid layout toggle
            HStack(spacing: 10) {
                DesktopChoice(
                    labels: [s.catalogPinned, s.catalogRunning, s.catalogRecent, s.catalogAll],
                    selection: CatalogViewFilter.allCases.firstIndex(of: catalogView) ?? 0
                ) { idx in
                    catalogView = CatalogViewFilter.allCases[idx]
                }
                .frame(minWidth: store.settings.language == .pl ? 430 : 350, maxWidth: 450, minHeight: 34, maxHeight: 34)

                Spacer(minLength: 8)

                DesktopChoice(
                    labels: [s.catalogListLayout, s.catalogGridLayout],
                    selection: catalogLayout == .list ? 0 : 1
                ) { idx in
                    catalogLayout = idx == 0 ? .list : .grid
                }
                .frame(width: 128, height: 34)
            }
            .padding(.horizontal, 28)

            // Search + Host + OS filter bar
            HStack(spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").foregroundStyle(Desktop.muted)
                    TextField(s.catalogSearchPlaceholder, text: $catalogSearch)
                        .textFieldStyle(.plain)
                    if !catalogSearch.isEmpty {
                        Button { catalogSearch = "" } label: {
                            Image(systemName: "xmark.circle.fill").foregroundStyle(Desktop.muted)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .frame(height: 34)
                .desktopPanel(radius: 9)

                DesktopDropdown(
                    title: s.catalogAllHosts,
                    selection: $catalogHostFilter,
                    options: hostOptions
                )

                DesktopDropdown(
                    title: s.catalogAllOs,
                    selection: $catalogOsFilter,
                    options: osOptions
                )

                if hiddenCount > 0 || catalogShowHidden {
                    Button {
                        catalogShowHidden.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: catalogShowHidden ? "eye" : "eye.slash")
                            Text("\(s.catalogShowHidden) (\(hiddenCount))")
                        }
                        .font(.system(size: 12, weight: .medium))
                    }
                    .buttonStyle(DesktopButton(catalogShowHidden ? .primary : .secondary))
                }
            }
            .padding(.horizontal, 28)

            if store.isLoadingCatalog {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(s.catalogLoadingLabel)
                        .font(.system(size: 12))
                        .foregroundStyle(Desktop.muted)
                    Spacer()
                }
                .padding(.horizontal, 28)
            }

            if !visibleNotices.isEmpty {
                VStack(spacing: 8) {
                    ForEach(visibleNotices, id: \.deviceId) { item in
                        HStack(alignment: .top, spacing: 10) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundStyle(.orange)
                                .padding(.top, 2)
                            VStack(alignment: .leading, spacing: 3) {
                                Text(item.deviceName)
                                    .font(.system(size: 13, weight: .semibold))
                                Text(item.message)
                                    .font(.system(size: 12))
                                    .foregroundStyle(Desktop.muted)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            Spacer(minLength: 8)
                            if let device = store.devices.first(where: { $0.deviceId == item.deviceId && $0.paired }) {
                                Button(s.permissions) {
                                    editingPermissionsDevice = device
                                }
                                .buttonStyle(DesktopButton(.secondary))
                            }
                        }
                        .padding(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .strokeBorder(Color.orange.opacity(0.3))
                        )
                    }
                }
                .padding(.horizontal, 28)
            }

            if filteredApps.isEmpty {
                VStack(spacing: 12) {
                    if store.isLoadingCatalog {
                        ProgressView()
                    } else {
                        Image(systemName: "square.grid.2x2")
                            .font(.system(size: 32))
                            .foregroundStyle(Desktop.muted)
                        Text(s.catalogEmptyTitle)
                            .font(.system(size: 18, weight: .bold))
                        Text(s.catalogEmptySubtitle)
                            .font(.system(size: 13))
                            .foregroundStyle(Desktop.muted)
                            .multilineTextAlignment(.center)
                            .frame(maxWidth: 380)
                        if catalogView != .all || !catalogSearch.isEmpty || !catalogHostFilter.isEmpty || !catalogOsFilter.isEmpty {
                            Button(s.catalogChooseAppPrompt) {
                                catalogView = .all
                                catalogSearch = ""
                                catalogHostFilter = ""
                                catalogOsFilter = ""
                            }
                            .buttonStyle(DesktopButton(.secondary))
                        }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    if catalogLayout == .list {
                        LazyVStack(spacing: 0) {
                            ForEach(filteredApps) { entry in
                                catalogRow(entry)
                                if entry.id != filteredApps.last?.id {
                                    Desktop.line.frame(height: 1)
                                }
                            }
                        }
                        .desktopPanel()
                        .padding(.horizontal, 28)
                        .padding(.bottom, 24)
                    } else {
                        LazyVGrid(
                            columns: [GridItem(.adaptive(minimum: 220), spacing: 14)],
                            spacing: 14
                        ) {
                            ForEach(filteredApps) { entry in
                                catalogCard(entry)
                            }
                        }
                        .padding(.horizontal, 28)
                        .padding(.bottom, 24)
                    }
                }
            }
        }
        .onAppear {
            previousCatalogCount = store.catalogApps.count
            if !didPickInitialCatalogView {
                didPickInitialCatalogView = true
                catalogView = CatalogFilterEngine.recommendedInitialView(for: store.catalogApps)
            }
            if !store.isLoadingCatalog {
                store.refreshCatalog(targetDeviceId: catalogHostFilter.isEmpty ? nil : catalogHostFilter)
            }
        }
        .onChange(of: store.catalogApps.count) { newCount in
            let transitionedFromEmpty = previousCatalogCount == 0 && newCount > 0
            previousCatalogCount = newCount
            if transitionedFromEmpty && catalogView == .pinned {
                let hasPinned = store.catalogApps.contains { $0.isAccessible && !$0.hidden && $0.pinned }
                if !hasPinned {
                    catalogView = .all
                }
            }
        }
    }

    private func catalogRow(_ entry: CatalogAppEntry) -> some View {
        CatalogAppRowView(
            entry: entry,
            memberWorkspaces: store.workspaces(containing: entry),
            allWorkspaces: store.workspaces,
            s: s,
            onTogglePin: { store.togglePinCatalogApp(entry) },
            onLaunch: { store.launchCatalogApp(entry) },
            onToggleWorkspace: { workspaceId in
                store.toggleAppInWorkspace(entry, workspaceId: workspaceId)
            },
            onNewWorkspaceWithApp: {
                workspaceEditorRequest = .createWithApp(entry)
            },
            onToggleHidden: {
                store.setHiddenCatalogApp(entry, hidden: !entry.hidden)
            }
        )
    }

    private func catalogCard(_ entry: CatalogAppEntry) -> some View {
        CatalogAppCardView(
            entry: entry,
            memberWorkspaces: store.workspaces(containing: entry),
            allWorkspaces: store.workspaces,
            s: s,
            onTogglePin: { store.togglePinCatalogApp(entry) },
            onLaunch: { store.launchCatalogApp(entry) },
            onToggleWorkspace: { workspaceId in
                store.toggleAppInWorkspace(entry, workspaceId: workspaceId)
            },
            onNewWorkspaceWithApp: {
                workspaceEditorRequest = .createWithApp(entry)
            },
            onToggleHidden: {
                store.setHiddenCatalogApp(entry, hidden: !entry.hidden)
            }
        )
    }

    // MARK: - Workspaces Pane

    private var workspacesPane: some View {
        VStack(spacing: 12) {
            if store.isLoadingCatalog && !store.workspaces.isEmpty {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(s.catalogLoadingLabel)
                        .font(.system(size: 12))
                        .foregroundStyle(Desktop.muted)
                    Spacer()
                }
                .padding(.horizontal, 28)
            }

            if store.workspaces.isEmpty {
                VStack(spacing: 14) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .fill(Desktop.soft)
                        Image(systemName: "rectangle.3.group")
                            .font(.system(size: 28, weight: .semibold))
                            .foregroundStyle(Desktop.accent)
                    }
                    .frame(width: 60, height: 60)

                    Text(s.workspacesEmptyTitle)
                        .font(.system(size: 19, weight: .bold))
                    Text(s.workspacesEmptySubtitle)
                        .font(.system(size: 13))
                        .foregroundStyle(Desktop.muted)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 400)
                        .fixedSize(horizontal: false, vertical: true)

                    Button {
                        workspaceEditorRequest = .createNew
                    } label: {
                        Label(s.workspaceCreate, systemImage: "plus")
                    }
                    .buttonStyle(DesktopButton(.primary))
                    .padding(.top, 4)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    VStack(spacing: 14) {
                        ForEach(store.workspaces) { workspace in
                            workspaceCard(workspace)
                        }
                    }
                    .padding(.horizontal, 28)
                    .padding(.bottom, 24)
                }
            }
        }
        .onAppear {
            if store.catalogApps.isEmpty && !store.isLoadingCatalog {
                store.refreshCatalog()
            }
        }
    }

    private func workspaceCard(_ workspace: WorkspaceSummary) -> some View {
        let evaluated = store.evaluateWorkspaceTargets(workspace)
        let catalogStillBootstrapping = store.isLoadingCatalog && store.catalogApps.isEmpty
        let availableCount = evaluated.filter(\.availability.isAvailable).count
        let hasUnavailable = !catalogStillBootstrapping
            && evaluated.contains { !$0.availability.isAvailable }
        let canLaunch: Bool = {
            guard !workspace.targets.isEmpty else { return false }
            if catalogStillBootstrapping { return true }
            if store.catalogApps.isEmpty {
                // Allow click to trigger refresh-then-launch if at least one host is not known offline.
                return evaluated.contains { $0.availability != .hostOffline }
            }
            return availableCount > 0
        }()

        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Desktop.soft)
                    Image(systemName: "rectangle.3.group.fill")
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(Desktop.accent)
                }
                .frame(width: 36, height: 36)

                VStack(alignment: .leading, spacing: 3) {
                    Text(workspace.name)
                        .font(.system(size: 15, weight: .semibold))
                        .lineLimit(1)
                    Text("\(workspace.targets.count) \(s.workspaceTargetsCount)")
                        .font(.system(size: 12))
                        .foregroundStyle(Desktop.muted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                Button {
                    workspaceEditorRequest = .edit(workspace)
                } label: {
                    Label(s.workspaceEdit, systemImage: "pencil")
                }
                .buttonStyle(DesktopButton(.secondary))
                .help(s.workspaceEdit)

                Button {
                    pendingDeleteWorkspace = workspace
                } label: {
                    Image(systemName: "trash")
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(Desktop.danger)
                        .frame(width: 30)
                }
                .buttonStyle(DesktopButton(.icon))
                .accessibilityLabel(s.workspaceDelete)
                .help(s.workspaceDelete)

                Button {
                    store.launchWorkspace(workspace)
                } label: {
                    Text(s.workspaceLaunchAll)
                }
                .buttonStyle(DesktopButton(.primary))
                .disabled(!canLaunch)
            }

            if !evaluated.isEmpty {
                FlowLayout(horizontalSpacing: 8, verticalSpacing: 8) {
                    ForEach(evaluated, id: \.target.id) { item in
                        workspaceTargetChip(
                            target: item.target,
                            availability: item.availability,
                            suppressUnavailableStyling: catalogStillBootstrapping
                        )
                    }
                }
            }

            if hasUnavailable && !workspace.suppressIncompleteWarning {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(.orange)
                    Text(s.workspaceIncompleteWarning)
                        .font(.system(size: 12))
                        .foregroundStyle(Desktop.muted)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.orange.opacity(0.09), in: RoundedRectangle(cornerRadius: 8))
                .overlay(
                    RoundedRectangle(cornerRadius: 8)
                        .strokeBorder(Color.orange.opacity(0.25))
                )
            }
        }
        .padding(16)
        .desktopPanel()
    }

    private func workspaceTargetChip(
        target: WorkspaceTarget,
        availability: WorkspaceTargetAvailability,
        suppressUnavailableStyling: Bool
    ) -> some View {
        let hostName = store.resolvedHostName(for: target)
        let isDimmed = !suppressUnavailableStyling && !availability.isAvailable
        let running = availability.catalogEntry?.running ?? false
        let statusHint: String? = {
            guard isDimmed else { return nil }
            switch availability {
            case .hostOffline:
                return s.workspaceHostOfflineBadge
            case .unavailable:
                return s.workspaceTargetUnavailableBadge
            case .available:
                return nil
            }
        }()

        return HStack(spacing: 7) {
            AppIconBadge(
                name: target.displayName,
                appId: target.appId,
                running: running,
                size: 20
            )
            Text(target.displayName)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Desktop.ink)
                .lineLimit(1)
            Text("· \(hostName)")
                .font(.system(size: 11))
                .foregroundStyle(Desktop.muted)
                .lineLimit(1)
            if let statusHint {
                Image(systemName: availability == .hostOffline ? "wifi.slash" : "exclamationmark.circle")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.orange)
                    .help(statusHint)
            }
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(Desktop.hover.opacity(0.65), in: RoundedRectangle(cornerRadius: 8))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Desktop.line.opacity(0.8))
        )
        .opacity(isDimmed ? 0.55 : 1.0)
        .help(statusHint.map { "\(target.displayName) · \(hostName) — \($0)" } ?? "\(target.displayName) · \(hostName)")
    }

    // MARK: - Device Details Sheet

    private func deviceDetailsSheet(_ device: DeviceEntry) -> some View {
        let notice = store.capabilityNotice(for: device)
        return VStack(alignment: .leading, spacing: 14) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text(device.name)
                        .font(.title3.weight(.semibold))
                    Text(device.address ?? device.deviceId)
                        .font(.caption.monospaced())
                        .foregroundStyle(Desktop.muted)
                }
                Spacer()
                Button(s.close) { detailsDevice = nil }
                    .keyboardShortcut(.cancelAction)
            }
            Divider()

            if let notice {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "info.circle.fill")
                        .foregroundStyle(.orange)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(notice.title(in: s)).font(.callout.weight(.semibold))
                        Text(notice.detail(in: s)).font(.caption).foregroundStyle(Desktop.muted)
                    }
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
            }

            HStack(spacing: 10) {
                Button(s.desktopAction) {
                    detailsDevice = nil
                    store.connect(to: device)
                }
                .buttonStyle(DesktopButton(.primary))
                .disabled(!device.paired || !device.canConnect || device.address == nil)

                Button(s.appsAction) {
                    detailsDevice = nil
                    catalogHostFilter = device.deviceId
                    selectedTab = .apps
                    store.refreshCatalog(targetDeviceId: device.deviceId)
                }
                .buttonStyle(DesktopButton(.secondary))
                .disabled(!device.paired || !device.online)

                Spacer()
                if device.paired {
                    Button(s.permissions) {
                        detailsDevice = nil
                        editingPermissionsDevice = device
                    }
                    .buttonStyle(DesktopButton(.secondary))
                }
            }
        }
        .padding(18)
        .frame(width: 440)
        .background(Desktop.canvas)
    }
}
