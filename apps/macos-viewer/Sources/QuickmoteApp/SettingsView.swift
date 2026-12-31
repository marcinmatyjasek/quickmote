import QuickmoteAppCore
import SwiftUI

/// Native macOS preferences pane for language, host streaming, viewer client, and binary paths.
struct SettingsView: View {
    @ObservedObject var store: QuickmoteStore
    private var storageLocked: Bool {
        store.settings.shareAtLogin || store.hostState.isRunning || !store.activeSessionIds.isEmpty
    }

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
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                settingsGroup {
                    HStack {
                        Text(s.languageLabel)
                        Spacer()
                        Picker(s.languageLabel, selection: $store.settings.language) {
                            Text("English (EN)").tag(AppLanguage.en)
                            Text("Polski (PL)").tag(AppLanguage.pl)
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .fixedSize()
                    }
                }

                settingsGroup(s.hostSectionTitle) {
                    Toggle(store.setup.login, isOn: Binding(
                        get: { store.settings.shareAtLogin }, set: store.setLoginSharing
                    )).disabled(store.settings.portableMode)
                    Text(store.setup.startHelp).font(.caption).foregroundStyle(.secondary)
                    HStack {
                        Text(s.hostPortLabel)
                        Spacer()
                        TextField(
                            "4433",
                            value: $store.settings.hostPort,
                            format: .number.grouping(.never)
                        )
                        .labelsHidden()
                        .accessibilityLabel(s.hostPortLabel)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                        .multilineTextAlignment(.trailing)
                    }

                    HStack {
                        Text(s.hostFpsLabel)
                        Spacer()
                        Picker(s.hostFpsLabel, selection: $store.settings.hostFps) {
                            Text("30 FPS").tag(UInt32(30))
                            Text("60 FPS").tag(UInt32(60))
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .fixedSize()
                    }

                    HStack {
                        Text(s.cursorModeLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.cursorModeLabel,
                            selection: $store.settings.cursorMode,
                            options: [
                                (.local, s.cursorLocal),
                                (.embedded, s.cursorEmbedded),
                            ]
                        )
                    }

                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(s.appInputModeLabel)
                            Spacer()
                            DesktopDropdown(
                                title: s.appInputModeLabel,
                                selection: $store.settings.appInputMode,
                                options: [
                                    (.background, s.appInputBackground),
                                    (.foreground, s.appInputForeground),
                                ]
                            )
                        }
                        Text(s.appInputModeHelp)
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }

                    HStack {
                        Text(s.qualityProfileLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.qualityProfileLabel,
                            selection: $store.settings.qualityProfile,
                            options: [
                                (.auto, s.qualityProfileAuto),
                                (.coding, s.qualityProfileCoding),
                                (.balanced, s.qualityProfileBalanced),
                                (.ultraLowLatency, s.qualityProfileUltraLowLatency),
                                (.maxQuality, s.qualityProfileMaxQuality),
                            ]
                        )
                    }

                    HStack {
                        Text(s.resolutionScaleLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.resolutionScaleLabel,
                            selection: $store.settings.resolutionScale,
                            options: [
                                (.auto, s.resolutionScaleAuto),
                                (.native, s.resolutionScaleNative),
                                (.scale75, s.resolutionScale75),
                                (.scale50, s.resolutionScale50),
                            ]
                        )
                    }

                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(s.maxBitrateLabel)
                            Spacer()
                            TextField(
                                s.maxBitrateAutoPlaceholder,
                                text: maxBitrateBinding
                            )
                            .labelsHidden()
                            .accessibilityLabel(s.maxBitrateLabel)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 110)
                            .multilineTextAlignment(.trailing)
                        }
                        Text(s.maxBitrateHelp)
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }
                }

                settingsGroup(s.clientSectionTitle) {
                    HStack {
                        Text(s.inputModeLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.inputModeLabel,
                            selection: $store.settings.inputMode,
                            options: [
                                (.autoTranslate, s.inputAutoTranslate),
                                (.physical, s.inputPhysical),
                            ]
                        )
                    }

                    Toggle(store.setup.gestures, isOn: $store.settings.captureGestures)
                    Toggle(s.cornerDwellLabel, isOn: $store.settings.enableCornerDwell)
                    Toggle(s.gameModeLabel, isOn: $store.settings.gameModeEnabled)

                    HStack {
                        Text(s.defaultDeviceActionLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.defaultDeviceActionLabel,
                            selection: $store.settings.defaultDeviceAction,
                            options: [
                                (.desktop, s.desktopAction),
                                (.apps, s.appsAction),
                                (.details, s.detailsAction),
                            ]
                        )
                    }

                    HStack {
                        Text(s.startupTabLabel)
                        Spacer()
                        DesktopDropdown(
                            title: s.startupTabLabel,
                            selection: $store.settings.startupTab,
                            options: [
                                (.devices, s.tabDevices),
                                (.apps, s.tabApps),
                                (.workspaces, s.tabWorkspaces),
                            ]
                        )
                    }

                    Toggle(isOn: $store.settings.portableMode) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(s.portableModeLabel)
                            Text(s.portableModeHelp)
                                .font(.caption)
                                .foregroundColor(.secondary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }

                    .disabled(storageLocked)
                    if store.settings.portableMode {
                        Toggle(isOn: $store.settings.rememberPairing) {
                            Text(s.rememberPairingLabel).frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .disabled(storageLocked)
                    }

                    Toggle(isOn: $store.settings.allowLoopback) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(s.allowLoopbackLabel)
                            Text(s.allowLoopbackHelp)
                                .font(.caption)
                                .foregroundColor(.secondary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }

                settingsGroup(s.macPermissionsCardTitle) {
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

                settingsGroup(s.binariesSectionTitle) {
                    binaryRow(label: s.cliBinaryLabel, path: store.cliBinaryPath)
                    binaryRow(label: s.viewerBinaryLabel, path: store.viewerBinaryPath)
                }
            }
            .padding(.horizontal, 28)
            .padding(.bottom, 24)
        }
        .toggleStyle(.switch)
    }

    private func settingsGroup<Content: View>(_ title: String? = nil, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            if let title {
                Text(title).font(.system(size: 15, weight: .semibold))
            }
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .desktopPanel()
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
