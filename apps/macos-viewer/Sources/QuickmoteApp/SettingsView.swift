import QuickmoteAppCore
import SwiftUI

/// Native macOS preferences pane for language, host streaming, viewer client, and binary paths.
struct SettingsView: View {
    @ObservedObject var store: QuickmoteStore
    private var s: AppStrings { store.strings }

    private var maxBitrateBinding: Binding<String> {
        Binding(
            get: {
                guard let kbps = store.settings.maxBitrateKbps, kbps > 0 else { return "" }
                return String(kbps)
            },
            set: { newValue in
                let trimmed = newValue.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty {
                    store.settings.maxBitrateKbps = nil
                } else if let parsed = UInt32(trimmed), parsed > 0 {
                    store.settings.maxBitrateKbps = parsed
                }
            }
        )
    }

    var body: some View {
        Form {
            Section(s.settingsTitle) {
                Picker(s.languageLabel, selection: $store.settings.language) {
                    Text("English (EN)").tag(AppLanguage.en)
                    Text("Polski (PL)").tag(AppLanguage.pl)
                }
                .pickerStyle(.segmented)
            }

            Section(s.hostSectionTitle) {
                HStack {
                    Text(s.hostPortLabel)
                    Spacer()
                    TextField(
                        "4433",
                        value: $store.settings.hostPort,
                        format: .number.grouping(.never)
                    )
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 90)
                    .multilineTextAlignment(.trailing)
                }

                Picker(s.hostFpsLabel, selection: $store.settings.hostFps) {
                    Text("30 FPS").tag(UInt32(30))
                    Text("60 FPS").tag(UInt32(60))
                }
                .pickerStyle(.segmented)

                Picker(s.cursorModeLabel, selection: $store.settings.cursorMode) {
                    Text(s.cursorLocal).tag(CursorMode.local)
                    Text(s.cursorEmbedded).tag(CursorMode.embedded)
                }

                Picker(s.qualityProfileLabel, selection: $store.settings.qualityProfile) {
                    Text(s.qualityProfileAuto).tag(QualityProfileChoice.auto)
                    Text(s.qualityProfileCoding).tag(QualityProfileChoice.coding)
                    Text(s.qualityProfileBalanced).tag(QualityProfileChoice.balanced)
                    Text(s.qualityProfileUltraLowLatency).tag(QualityProfileChoice.ultraLowLatency)
                    Text(s.qualityProfileMaxQuality).tag(QualityProfileChoice.maxQuality)
                }

                Picker(s.resolutionScaleLabel, selection: $store.settings.resolutionScale) {
                    Text(s.resolutionScaleAuto).tag(ResolutionScaleChoice.auto)
                    Text(s.resolutionScaleNative).tag(ResolutionScaleChoice.native)
                    Text(s.resolutionScale75).tag(ResolutionScaleChoice.scale75)
                    Text(s.resolutionScale50).tag(ResolutionScaleChoice.scale50)
                }

                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Text(s.maxBitrateLabel)
                        Spacer()
                        TextField(
                            s.maxBitrateAutoPlaceholder,
                            text: maxBitrateBinding
                        )
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 110)
                        .multilineTextAlignment(.trailing)
                    }
                    Text(s.maxBitrateHelp)
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
            }

            Section(s.clientSectionTitle) {
                Picker(s.inputModeLabel, selection: $store.settings.inputMode) {
                    Text(s.inputAutoTranslate).tag(InputMode.autoTranslate)
                    Text(s.inputPhysical).tag(InputMode.physical)
                }

                Toggle(isOn: $store.settings.portableMode) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(s.portableModeLabel)
                        Text(s.portableModeHelp)
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }
                }

                if store.settings.portableMode {
                    Toggle(s.rememberPairingLabel, isOn: $store.settings.rememberPairing)
                }

                Toggle(isOn: $store.settings.allowLoopback) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(s.allowLoopbackLabel)
                        Text(s.allowLoopbackHelp)
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }
                }
            }

            Section(s.macPermissionsCardTitle) {
                permissionRow(
                    label: s.accessibilityPermissionLabel,
                    description: s.accessibilityPermissionDesc,
                    granted: store.permissions.accessibilityGranted,
                    buttonLabel: s.openAccessibilitySettings,
                    action: { store.requestAccessibilityPermission() }
                )
                permissionRow(
                    label: s.inputMonitoringPermissionLabel,
                    description: s.inputMonitoringPermissionDesc,
                    granted: store.permissions.inputMonitoringGranted,
                    buttonLabel: s.openInputMonitoringSettings,
                    action: { store.requestInputMonitoringPermission() }
                )
                permissionRow(
                    label: s.screenRecordingPermissionLabel,
                    description: s.screenRecordingPermissionDesc,
                    granted: store.permissions.screenRecordingGranted,
                    buttonLabel: s.openPrivacySettings,
                    action: { store.openScreenRecordingSettings() }
                )
            }

            Section(s.binariesSectionTitle) {
                binaryRow(label: s.cliBinaryLabel, path: store.cliBinaryPath)
                binaryRow(label: s.viewerBinaryLabel, path: store.viewerBinaryPath)
            }
        }
        .formStyle(.grouped)
        .padding(.vertical, 6)
    }

    private func permissionRow(
        label: String,
        description: String,
        granted: Bool,
        buttonLabel: String,
        action: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: granted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .foregroundColor(granted ? .green : .orange)
            VStack(alignment: .leading, spacing: 2) {
                Text(label)
                Text(description)
                    .font(.caption)
                    .foregroundColor(.secondary)
            }
            Spacer()
            if granted {
                Text(s.permissionGrantedBadge)
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.green)
            } else {
                Button(buttonLabel, action: action)
                    .buttonStyle(.bordered)
                    .controlSize(.small)
            }
        }
    }

    private func binaryRow(label: String, path: String?) -> some View {
        HStack(spacing: 8) {
            Image(systemName: path != nil ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .foregroundColor(path != nil ? .green : .orange)
            Text(label)
            Spacer()
            Text(path ?? s.binaryMissingWarning)
                .font(.system(.caption, design: .monospaced))
                .foregroundColor(path != nil ? .secondary : .orange)
                .lineLimit(1)
                .truncationMode(.middle)
        }
    }
}
