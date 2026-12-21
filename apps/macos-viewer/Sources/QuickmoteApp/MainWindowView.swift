import AppKit
import QuickmoteAppCore
import QuickmoteDesktop
import SwiftUI

enum AppTab: String, CaseIterable, Identifiable {
    case devices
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
    @State private var pendingRevokeDevice: DeviceEntry?
    @State private var copiedField: String?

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

    private var pageHeader: some View {
        HStack(spacing: 12) {
            Text(selectedTab == .devices ? s.tabDevices : selectedTab == .diagnostics ? s.tabDiagnostics : s.tabSettings)
                .font(.system(size: 26, weight: .bold))
            Spacer()
            if selectedTab != .settings {
                Button { store.refreshAll() } label: {
                    if store.isRefreshing {
                        ProgressView().controlSize(.small).frame(width: 32)
                    } else {
                        Image(systemName: "arrow.clockwise").font(.system(size: 16)).frame(width: 32)
                    }
                }
                .buttonStyle(DesktopButton(.icon))
                .disabled(store.isRefreshing)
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
                            waiting: store.waiting[device.id]?.label(store.setup), networkOnly: store.setup.networkOnly, s: s,
                            onConnect: { store.connect(to: device) },
                            onDisconnect: { store.disconnect(deviceId: device.id) },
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
}
