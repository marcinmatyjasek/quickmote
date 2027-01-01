import QuickmoteAppCore
import SwiftUI

/// Modal sheet for updating per-device guided permission presets and granular `view`, `control`,
/// and `clipboard` grants (showing only missing grants).
struct PermissionsSheetView: View {
    @ObservedObject var store: QuickmoteStore
    let device: DeviceEntry
    @Environment(\.dismiss) private var dismiss

    @State private var selectedPreset: PermissionPresetChoice
    @State private var permissions: PermissionSet
    @State private var isSaving: Bool = false
    @State private var localError: String?

    init(store: QuickmoteStore, device: DeviceEntry) {
        self.store = store
        self.device = device
        let parsed = device.parsedPermissions
        _permissions = State(initialValue: parsed)
        if parsed == .viewOnly {
            _selectedPreset = State(initialValue: .viewOnly)
        } else if parsed == .mvpDefault {
            _selectedPreset = State(initialValue: .myDevices)
        } else {
            _selectedPreset = State(initialValue: .custom)
        }
    }

    private var s: AppStrings { store.strings }

    private var activeGrantTokens: Set<String> {
        var tokens = Set(permissions.activeTokens)
        if permissions.view && permissions.control {
            tokens.insert("desktop")
            if selectedPreset == .myDevices || selectedPreset == .appsOnly {
                tokens.insert("apps")
            }
            if selectedPreset == .selectedApps {
                tokens.insert("apps.selected")
            }
        }
        return tokens
    }

    private var missingGrants: [String] {
        selectedPreset.missingGrants(given: activeGrantTokens)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(s.permissionsSheetTitle)
                        .font(.title3.weight(.semibold))
                    Text(device.name)
                        .font(.callout)
                        .foregroundColor(.secondary)
                }
                Spacer()
            }
            .padding(16)

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let error = localError {
                        Text(error)
                            .font(.callout)
                            .foregroundColor(.red)
                    }

                    VStack(alignment: .leading, spacing: 6) {
                        Text(s.permissionPresetLabel)
                            .font(.callout.weight(.semibold))
                        Picker(s.permissionPresetLabel, selection: $selectedPreset) {
                            ForEach(PermissionPresetChoice.allCases) { preset in
                                Text(preset.title(for: store.settings.language)).tag(preset)
                            }
                        }
                        .labelsHidden()
                        .onChange(of: selectedPreset) { preset in
                            if preset != .custom {
                                permissions = preset.defaultPermissionSet
                            }
                        }
                        Text(selectedPreset.description(for: store.settings.language))
                            .font(.caption)
                            .foregroundColor(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }

                    // Show only missing grants required by the chosen preset
                    if !missingGrants.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(s.missingGrantsHeader)
                                .font(.caption.weight(.semibold))
                                .foregroundColor(.orange)
                            Text(missingGrants.joined(separator: ", "))
                                .font(.caption.monospaced())
                                .foregroundColor(.secondary)
                        }
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
                    } else {
                        Label(s.allGrantsSatisfied, systemImage: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundColor(.green)
                    }

                    Divider()

                    permissionRow(
                        title: s.permissionView,
                        description: s.permissionViewDesc,
                        icon: "eye",
                        isOn: Binding(
                            get: { permissions.view },
                            set: { permissions.view = $0; selectedPreset = .custom }
                        )
                    )
                    permissionRow(
                        title: s.permissionControl,
                        description: s.permissionControlDesc,
                        icon: "cursorarrow.click",
                        isOn: Binding(
                            get: { permissions.control },
                            set: { permissions.control = $0; selectedPreset = .custom }
                        )
                    )
                    permissionRow(
                        title: s.permissionClipboard,
                        description: s.permissionClipboardDesc,
                        icon: "doc.on.clipboard",
                        isOn: Binding(
                            get: { permissions.clipboard },
                            set: { permissions.clipboard = $0; selectedPreset = .custom }
                        )
                    )
                }
                .padding(16)
            }

            Divider()

            HStack {
                Spacer()
                Button(s.cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button {
                    savePermissions()
                } label: {
                    if isSaving {
                        ProgressView().controlSize(.small)
                    } else {
                        Text(s.save)
                    }
                }
                .buttonStyle(DesktopButton(.primary))
                .keyboardShortcut(.defaultAction)
                .disabled(isSaving)
            }
            .padding(14)
        }
        .frame(width: 480, height: 430)
        .background(Desktop.canvas)
    }

    private func permissionRow(
        title: String,
        description: String,
        icon: String,
        isOn: Binding<Bool>
    ) -> some View {
        Toggle(isOn: isOn) {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .frame(width: 20)
                    .foregroundColor(.accentColor)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.body.weight(.medium))
                    Text(description)
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
            }
        }
        .toggleStyle(.checkbox)
    }

    private func savePermissions() {
        isSaving = true
        localError = nil
        Task {
            defer { isSaving = false }
            do {
                if selectedPreset == .custom {
                    try await store.updatePermissions(deviceId: device.deviceId, permissions: permissions)
                } else {
                    try await store.applyAccessPreset(deviceId: device.deviceId, preset: selectedPreset)
                }
                dismiss()
            } catch {
                localError = error.localizedDescription
            }
        }
    }
}
