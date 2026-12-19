import QuickmoteAppCore
import SwiftUI

/// Modal sheet for updating per-device `view`, `control`, and `clipboard` permissions.
struct PermissionsSheetView: View {
    @ObservedObject var store: QuickmoteStore
    let device: DeviceEntry
    @Environment(\.dismiss) private var dismiss

    @State private var permissions: PermissionSet
    @State private var isSaving: Bool = false
    @State private var localError: String?

    init(store: QuickmoteStore, device: DeviceEntry) {
        self.store = store
        self.device = device
        _permissions = State(initialValue: device.parsedPermissions)
    }

    private var s: AppStrings { store.strings }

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

            VStack(alignment: .leading, spacing: 14) {
                if let error = localError {
                    Text(error)
                        .font(.callout)
                        .foregroundColor(.red)
                }

                permissionRow(
                    title: s.permissionView,
                    description: s.permissionViewDesc,
                    icon: "eye",
                    isOn: $permissions.view
                )
                permissionRow(
                    title: s.permissionControl,
                    description: s.permissionControlDesc,
                    icon: "cursorarrow.click",
                    isOn: $permissions.control
                )
                permissionRow(
                    title: s.permissionClipboard,
                    description: s.permissionClipboardDesc,
                    icon: "doc.on.clipboard",
                    isOn: $permissions.clipboard
                )
            }
            .padding(16)

            Spacer()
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
        .frame(width: 440, height: 320)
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
                try await store.updatePermissions(deviceId: device.deviceId, permissions: permissions)
                dismiss()
            } catch {
                localError = error.localizedDescription
            }
        }
    }
}
