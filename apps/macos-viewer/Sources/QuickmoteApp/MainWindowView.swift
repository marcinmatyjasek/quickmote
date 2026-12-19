import AppKit
import QuickmoteAppCore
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
    @State private var showPairingSheet: Bool = false
    @State private var showAddDeviceSheet: Bool = false
    @State private var pairingTargetDevice: DeviceEntry?
    @State private var editingPermissionsDevice: DeviceEntry?
    @State private var pendingRevokeDevice: DeviceEntry?
    @State private var copiedField: String?

    private var s: AppStrings { store.strings }

    var body: some View {
        VStack(spacing: 0) {
            hostStatusHeader
            Divider()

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

            HStack(spacing: 0) {
                sidebar
                Divider()
                detailPane
            }
        }
        .frame(minWidth: 860, minHeight: 600)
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

    // MARK: - Top Host Status Header

    private var hostStatusHeader: some View {
        HStack(spacing: 16) {
            HStack(spacing: 10) {
                Circle()
                    .fill(hostStatusColor)
                    .frame(width: 11, height: 11)
                    .shadow(color: hostStatusColor.opacity(0.45), radius: 3)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        Text(s.acceptIncomingConnections)
                            .font(.headline)
                        Toggle(
                            "",
                            isOn: Binding(
                                get: { store.hostState.isRunning },
                                set: { store.setHostEnabled($0) }
                            )
                        )
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .controlSize(.small)
                    }

                    Text(hostStatusSubtitle)
                        .font(.caption)
                        .foregroundColor(.secondary)
                        .lineLimit(1)
                        .help(hostStatusSubtitle)
                }
            }

            Spacer(minLength: 12)

            // Address & Fingerprint quick-copy chips
            if let addr = store.hostState.listeningAddress ?? Optional(store.advertisedHostAddress) {
                copyableChip(
                    id: "addr",
                    label: s.addressLabel,
                    value: addr,
                    displayValue: addr
                )
            }

            if let fp = store.hostState.fingerprint ?? store.status?.fingerprint, !fp.isEmpty {
                copyableChip(
                    id: "fp",
                    label: s.fingerprintLabel,
                    value: fp,
                    displayValue: String(fp.prefix(17)) + "…"
                )
            }

            Button {
                showPairingSheet = true
            } label: {
                Label(s.pairDeviceQr, systemImage: "qrcode")
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.regular)

            Picker("", selection: $store.settings.language) {
                ForEach(AppLanguage.allCases, id: \.self) { lang in
                    Text(lang.shortLabel).tag(lang)
                }
            }
            .pickerStyle(.segmented)
            .frame(width: 78)

            Button {
                store.refreshAll()
            } label: {
                Image(systemName: "arrow.clockwise")
                    .rotationEffect(.degrees(store.isRefreshing ? 360 : 0))
            }
            .buttonStyle(.bordered)
            .help(s.refreshAction)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
        .background(Color(nsColor: .windowBackgroundColor))
    }

    private func copyableChip(id: String, label: String, value: String, displayValue: String) -> some View {
        Button {
            store.copyToPasteboard(value)
            copiedField = id
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                if copiedField == id {
                    copiedField = nil
                }
            }
        } label: {
            HStack(spacing: 6) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(label)
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundColor(.secondary)
                    Text(copiedField == id ? s.copiedFeedback : displayValue)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundColor(copiedField == id ? .green : .primary)
                }
                Image(systemName: copiedField == id ? "checkmark" : "doc.on.doc")
                    .font(.caption2)
                    .foregroundColor(copiedField == id ? .green : .secondary)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(Color(nsColor: .controlBackgroundColor))
            .cornerRadius(6)
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(Color.primary.opacity(0.08), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
        .help("\(s.copyAction): \(value)")
    }

    private var hostStatusColor: Color {
        switch store.hostState {
        case .stopped: return .gray
        case .starting: return .orange
        case .listening: return .green
        case .clientConnected: return .blue
        case .error: return .red
        }
    }

    private var hostStatusSubtitle: String {
        switch store.hostState {
        case .stopped: return s.hostStopped
        case .starting: return s.hostStarting
        case .listening(let addr, _): return "\(s.hostListening) · \(addr)"
        case .clientConnected(let addr, _): return "\(s.hostClientConnected) · \(addr)"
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

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 6) {
            sidebarButton(tab: .devices, title: s.tabDevices, icon: "desktopcomputer", badge: store.devices.count)
            sidebarButton(tab: .diagnostics, title: s.tabDiagnostics, icon: "waveform.path.ecg", badge: nil)
            sidebarButton(tab: .settings, title: s.tabSettings, icon: "gearshape", badge: nil)

            Spacer()

            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Circle()
                        .fill(store.status?.tailscale.available == true ? Color.green : Color.orange)
                        .frame(width: 7, height: 7)
                    Text("Tailscale")
                        .font(.caption.weight(.semibold))
                }
                Text(
                    store.status?.tailscale.available == true
                        ? "\(store.status?.tailscale.onlinePeers ?? 0) / \(store.status?.tailscale.peerCount ?? 0) \(s.onlineStatus.lowercased())"
                        : s.tailscaleUnavailableLabel
                )
                .font(.caption2)
                .foregroundColor(.secondary)
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor))
            .cornerRadius(8)
        }
        .padding(12)
        .frame(width: 196)
        .background(Color(nsColor: .underPageBackgroundColor).opacity(0.6))
    }

    private func sidebarButton(tab: AppTab, title: String, icon: String, badge: Int?) -> some View {
        let selected = selectedTab == tab
        return Button {
            selectedTab = tab
        } label: {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .frame(width: 18)
                Text(title)
                    .font(.body.weight(selected ? .semibold : .regular))
                Spacer()
                if let badge, badge > 0 {
                    Text("\(badge)")
                        .font(.caption2.monospacedDigit())
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(selected ? Color.white.opacity(0.25) : Color.secondary.opacity(0.18))
                        .cornerRadius(8)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? Color.accentColor : Color.clear)
            .foregroundColor(selected ? .white : .primary)
            .cornerRadius(7)
        }
        .buttonStyle(.plain)
    }

    // MARK: - Detail Pane

    @ViewBuilder
    private var detailPane: some View {
        switch selectedTab {
        case .devices:
            devicesPane
        case .diagnostics:
            DiagnosticsView(store: store)
        case .settings:
            SettingsView(store: store)
        }
    }

    private var filteredDevices: [DeviceEntry] {
        let q = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return store.devices }
        return store.devices.filter { device in
            device.name.lowercased().contains(q)
                || device.deviceId.lowercased().contains(q)
                || (device.address?.lowercased().contains(q) ?? false)
        }
    }

    private var devicesPane: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass")
                        .foregroundColor(.secondary)
                    TextField(s.searchPlaceholder, text: $searchQuery)
                        .textFieldStyle(.plain)
                    if !searchQuery.isEmpty {
                        Button {
                            searchQuery = ""
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .foregroundColor(.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(Color(nsColor: .controlBackgroundColor))
                .cornerRadius(8)
                .overlay(
                    RoundedRectangle(cornerRadius: 8)
                        .stroke(Color.primary.opacity(0.08), lineWidth: 1)
                )

                Button {
                    showAddDeviceSheet = true
                } label: {
                    Label(s.addOrPairButton, systemImage: "plus")
                }
                .buttonStyle(.borderedProminent)
            }
            .padding(16)

            Divider()

            let favorites = filteredDevices.filter { $0.favorite }
            let others = filteredDevices.filter { !$0.favorite }

            if filteredDevices.isEmpty {
                emptyDevicesView
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 18) {
                        if !favorites.isEmpty {
                            deviceSection(title: s.favoritesSection, icon: "star.fill", iconColor: .yellow, items: favorites)
                        }
                        if !others.isEmpty {
                            deviceSection(title: s.otherDevicesSection, icon: "laptopcomputer.and.iphone", iconColor: .secondary, items: others)
                        }
                    }
                    .padding(16)
                }
            }
        }
    }

    private func deviceSection(title: String, icon: String, iconColor: Color, items: [DeviceEntry]) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: icon)
                    .foregroundColor(iconColor)
                    .font(.caption)
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundColor(.secondary)
            }
            VStack(spacing: 8) {
                ForEach(items) { device in
                    DeviceRowView(
                        device: device,
                        isConnected: store.isConnected(deviceId: device.deviceId),
                        strings: s,
                        onConnect: { store.connect(to: device) },
                        onDisconnect: { store.disconnect(deviceId: device.deviceId) },
                        onPair: { pairingTargetDevice = device },
                        onToggleFavorite: { store.toggleFavorite(device: device) },
                        onEditPermissions: { editingPermissionsDevice = device },
                        onRevoke: { pendingRevokeDevice = device }
                    )
                }
            }
        }
    }

    private var emptyDevicesView: some View {
        VStack(spacing: 14) {
            Spacer()
            Image(systemName: "desktopcomputer.trianglebadge.exclamationmark")
                .font(.system(size: 40))
                .foregroundColor(.secondary)
            Text(s.emptyDevicesTitle)
                .font(.title3.weight(.semibold))
            Text(s.emptyDevicesSubtitle)
                .font(.callout)
                .foregroundColor(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 420)
            HStack(spacing: 12) {
                Button {
                    showPairingSheet = true
                } label: {
                    Label(s.pairDeviceQr, systemImage: "qrcode")
                }
                .buttonStyle(.borderedProminent)

                Button {
                    showAddDeviceSheet = true
                } label: {
                    Label(s.addDevice, systemImage: "plus")
                }
                .buttonStyle(.bordered)
            }
            Spacer()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(24)
    }
}

/// Individual device card row in the Devices list.
struct DeviceRowView: View {
    let device: DeviceEntry
    let isConnected: Bool
    let strings: AppStrings
    let onConnect: () -> Void
    let onDisconnect: () -> Void
    let onPair: () -> Void
    let onToggleFavorite: () -> Void
    let onEditPermissions: () -> Void
    let onRevoke: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Circle()
                .fill(isConnected ? Color.blue : (device.online ? Color.green : Color.gray.opacity(0.5)))
                .frame(width: 10, height: 10)

            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text(device.name)
                        .font(.headline)
                    connectionBadge
                    if isConnected {
                        pill(strings.connectedBadge, color: .blue)
                    } else if device.paired {
                        pill(strings.pairedBadge, color: .green)
                    } else {
                        pill(strings.unpairedBadge, color: .secondary)
                    }
                }

                HStack(spacing: 8) {
                    Text(device.address ?? strings.notAvailable)
                        .font(.system(.caption, design: .monospaced))
                        .foregroundColor(.secondary)

                    let tokens = device.parsedPermissions.activeTokens
                    if !tokens.isEmpty {
                        Text("·")
                            .foregroundColor(.secondary)
                        ForEach(tokens, id: \.self) { token in
                            Text(token)
                                .font(.caption2)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1)
                                .background(Color.accentColor.opacity(0.12))
                                .foregroundColor(.accentColor)
                                .cornerRadius(4)
                        }
                    }
                }
            }

            Spacer(minLength: 8)

            HStack(spacing: 6) {
                if device.paired {
                    Button {
                        onToggleFavorite()
                    } label: {
                        Image(systemName: device.favorite ? "star.fill" : "star")
                            .foregroundColor(device.favorite ? .yellow : .secondary)
                    }
                    .buttonStyle(.borderless)
                    .help(strings.favoriteToggleTooltip)
                }

                if isConnected {
                    Button {
                        onDisconnect()
                    } label: {
                        Label(strings.disconnect, systemImage: "stop.circle.fill")
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.red)
                    .controlSize(.small)
                } else if !device.paired {
                    Button {
                        onPair()
                    } label: {
                        Label(strings.pairButton, systemImage: "qrcode")
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                } else {
                    Button {
                        onConnect()
                    } label: {
                        Label(strings.connect, systemImage: "play.fill")
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(!device.canConnect || device.address == nil)
                    .controlSize(.small)
                }

                if device.paired {
                    Button {
                        onEditPermissions()
                    } label: {
                        Image(systemName: "lock.shield")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .help(strings.permissions)
                }

                Button {
                    // Wake-on-LAN is intentionally disabled in MVP (planned for 0.3).
                } label: {
                    Image(systemName: "bolt.fill")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(true)
                .help("\(strings.wake): \(strings.wakePlannedTooltip)")

                if device.paired {
                    Button(role: .destructive) {
                        onRevoke()
                    } label: {
                        Image(systemName: "trash")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .help(strings.revoke)
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Color(nsColor: .controlBackgroundColor))
        .cornerRadius(10)
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .stroke(isConnected ? Color.blue.opacity(0.45) : Color.primary.opacity(0.07), lineWidth: 1)
        )
    }

    private var connectionBadge: some View {
        let lower = device.connectionType.lowercased()
        if lower.contains("direct") {
            return pill(strings.directBadge, color: .teal)
        } else if lower.contains("relay") {
            return pill(strings.relayedBadge, color: .orange)
        } else {
            return pill(strings.manualBadge, color: .purple)
        }
    }

    private func pill(_ text: String, color: Color) -> some View {
        Text(text)
            .font(.system(size: 10, weight: .medium))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(color.opacity(0.14))
            .foregroundColor(color)
            .cornerRadius(5)
    }
}
