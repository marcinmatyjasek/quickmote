import QuickmoteAppCore
import SwiftUI

/// Live telemetry and sanitized diagnostics dashboard backed by `quickmote-m2 diagnostics --json` & `status --json`.
struct DiagnosticsView: View {
    @ObservedObject var store: QuickmoteStore
    @State private var copiedFp: Bool = false

    private var s: AppStrings { store.strings }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Text(s.diagnosticsTitle)
                        .font(.title2.weight(.semibold))
                    Spacer()
                    Button {
                        store.refreshAll()
                    } label: {
                        Label(s.refreshAction, systemImage: "arrow.clockwise")
                    }
                    .buttonStyle(.bordered)
                }

                // Identity card
                diagCard(title: s.localIdentityCardTitle, icon: "key.fill") {
                    keyValueRow(s.deviceIdLabel, store.status?.deviceId ?? s.notAvailable, mono: true)
                    HStack {
                        Text(s.fingerprintLabel)
                            .foregroundColor(.secondary)
                        Spacer()
                        Text(store.status?.fingerprint ?? s.notAvailable)
                            .font(.system(.caption, design: .monospaced))
                            .lineLimit(1)
                            .truncationMode(.middle)
                        if let fp = store.status?.fingerprint {
                            Button {
                                store.copyToPasteboard(fp)
                                copiedFp = true
                                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                                    copiedFp = false
                                }
                            } label: {
                                Image(systemName: copiedFp ? "checkmark" : "doc.on.doc")
                                    .foregroundColor(copiedFp ? .green : .secondary)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    keyValueRow(s.storageModeLabel, store.status?.storageMode ?? s.notAvailable)
                }

                // macOS Privacy Permissions card
                diagCard(title: s.macPermissionsCardTitle, icon: "hand.raised.fill") {
                    permissionStatusRow(
                        label: s.accessibilityPermissionLabel,
                        description: s.accessibilityPermissionDesc,
                        granted: store.permissions.accessibilityGranted,
                        buttonLabel: s.openAccessibilitySettings,
                        action: { store.requestAccessibilityPermission() }
                    )
                    Divider()
                    permissionStatusRow(
                        label: s.inputMonitoringPermissionLabel,
                        description: s.inputMonitoringPermissionDesc,
                        granted: store.permissions.inputMonitoringGranted,
                        buttonLabel: s.openInputMonitoringSettings,
                        action: { store.requestInputMonitoringPermission() }
                    )
                    Divider()
                    permissionStatusRow(
                        label: s.screenRecordingPermissionLabel,
                        description: s.screenRecordingPermissionDesc,
                        granted: store.permissions.screenRecordingGranted,
                        buttonLabel: s.openPrivacySettings,
                        action: { store.openScreenRecordingSettings() }
                    )
                }

                LazyVGrid(columns: [GridItem(.flexible(), spacing: 14), GridItem(.flexible(), spacing: 14)], spacing: 14) {
                    // Platform & codecs
                    diagCard(title: s.platformCardTitle, icon: "cpu") {
                        keyValueRow(s.platformCardTitle, store.diagnostics?.platform ?? s.notAvailable, mono: true)
                        Divider()
                        Text(s.encodersCardTitle)
                            .font(.caption.weight(.semibold))
                            .foregroundColor(.secondary)
                        codecPills(store.diagnostics?.encoders ?? [])
                        Text(s.decodersCardTitle)
                            .font(.caption.weight(.semibold))
                            .foregroundColor(.secondary)
                            .padding(.top, 4)
                        codecPills(store.diagnostics?.decoders ?? [])
                    }

                    // Tailscale mesh
                    diagCard(title: s.tailscaleCardTitle, icon: "network") {
                        let ts = store.diagnostics?.tailscale ?? store.status?.tailscale
                        keyValueRow(
                            s.tailscaleCardTitle,
                            (ts?.available == true) ? s.tailscaleAvailableLabel : s.tailscaleUnavailableLabel
                        )
                        keyValueRow(s.tailscalePeersLabel, "\(ts?.peerCount ?? 0)")
                        keyValueRow(s.tailscaleOnlineLabel, "\(ts?.onlinePeers ?? 0)")
                        keyValueRow(s.tailscaleDirectLabel, "\(ts?.directPeers ?? 0)")
                        keyValueRow(s.tailscaleRelayedLabel, "\(ts?.relayedPeers ?? 0)")
                    }

                    // Resource footprint
                    diagCard(title: s.resourcesCardTitle, icon: "gauge.with.dots.needle.33percent") {
                        let rssText: String = {
                            if let rss = store.diagnostics?.processRssMb {
                                return String(format: "%.1f MB", rss)
                            }
                            return s.notAvailable
                        }()
                        let binText: String = {
                            if let bin = store.diagnostics?.binarySizeMb {
                                return String(format: "%.2f MB", bin)
                            }
                            return s.notAvailable
                        }()
                        keyValueRow(s.processRssLabel, rssText, mono: true)
                        keyValueRow(s.binarySizeLabel, binText, mono: true)
                    }

                    // Trust & sessions
                    diagCard(title: s.trustCardTitle, icon: "lock.shield.fill") {
                        keyValueRow(
                            s.pairedDevicesCountLabel,
                            "\(store.diagnostics?.pairedDevicesActive ?? store.status?.pairedDevicesActive ?? 0)"
                        )
                        keyValueRow(
                            s.activeSessionsCountLabel,
                            "\(max(store.activeSessionIds.count, store.status?.activeSessions ?? 0))"
                        )
                    }
                }
            }
            .padding(18)
        }
    }

    private func diagCard<Content: View>(
        title: String,
        icon: String,
        @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(title, systemImage: icon)
                .font(.headline)
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .controlBackgroundColor))
        .cornerRadius(10)
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .stroke(Color.primary.opacity(0.07), lineWidth: 1)
        )
    }

    private func permissionStatusRow(
        label: String,
        description: String,
        granted: Bool,
        buttonLabel: String,
        action: @escaping () -> Void
    ) -> some View {
        HStack(alignment: .center, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Image(systemName: granted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .foregroundColor(granted ? .green : .orange)
                    Text(label)
                        .font(.callout.weight(.semibold))
                    Text(granted ? s.permissionGrantedBadge : s.permissionMissingBadge)
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background((granted ? Color.green : Color.orange).opacity(0.16))
                        .foregroundColor(granted ? .green : .orange)
                        .cornerRadius(4)
                }
                Text(description)
                    .font(.caption)
                    .foregroundColor(.secondary)
            }
            Spacer(minLength: 8)
            if !granted {
                Button(buttonLabel, action: action)
                    .buttonStyle(.bordered)
                    .controlSize(.small)
            }
        }
    }

    private func keyValueRow(_ label: String, _ value: String, mono: Bool = false) -> some View {
        HStack {
            Text(label)
                .foregroundColor(.secondary)
            Spacer()
            Text(value)
                .font(mono ? .system(.callout, design: .monospaced) : .callout.weight(.medium))
        }
    }

    @ViewBuilder
    private func codecPills(_ items: [String]) -> some View {
        if items.isEmpty {
            Text(s.notAvailable)
                .font(.caption)
                .foregroundColor(.secondary)
        } else {
            HStack(spacing: 6) {
                ForEach(items, id: \.self) { item in
                    Text(item)
                        .font(.system(size: 11, design: .monospaced))
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(Color.accentColor.opacity(0.14))
                        .foregroundColor(.accentColor)
                        .cornerRadius(5)
                }
            }
        }
    }
}
