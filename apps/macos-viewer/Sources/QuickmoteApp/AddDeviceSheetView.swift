import QuickmoteAppCore
import SwiftUI

/// Modal sheet for adding a paired remote device manually or by pasting a `quickmote://pair?...` QR URI.
struct AddDeviceSheetView: View {
    @ObservedObject var store: QuickmoteStore
    @Environment(\.dismiss) private var dismiss

    @State private var qrUriInput: String = ""
    @State private var qrParseNotice: String?
    @State private var deviceName: String = ""
    @State private var deviceAddress: String = ""
    @State private var deviceFingerprint: String = ""
    @State private var permissions: PermissionSet = .mvpDefault
    @State private var favorite: Bool = false
    @State private var isSaving: Bool = false
    @State private var localError: String?

    private var s: AppStrings { store.strings }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Label(s.addDeviceSheetTitle, systemImage: "plus.circle")
                    .font(.title3.weight(.semibold))
                Spacer()
                Button(s.cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(16)

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let error = localError {
                        HStack(spacing: 8) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundColor(.red)
                            Text(error)
                                .font(.callout)
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.red.opacity(0.1))
                        .cornerRadius(8)
                    }

                    // Quick fill from QR URI
                    VStack(alignment: .leading, spacing: 8) {
                        Text(s.pasteQrUriLabel)
                            .font(.subheadline.weight(.semibold))
                        HStack(spacing: 8) {
                            TextField(s.pasteQrUriPlaceholder, text: $qrUriInput)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(.callout, design: .monospaced))
                                .onChange(of: qrUriInput) { newValue in
                                    if newValue.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("quickmote://pair?") {
                                        applyQrUri(silentErrors: true)
                                    }
                                }
                            Button(s.parseQrUriButton) {
                                applyQrUri(silentErrors: false)
                            }
                            .buttonStyle(.bordered)
                        }
                        if let notice = qrParseNotice {
                            Label(notice, systemImage: "checkmark.circle.fill")
                                .font(.caption)
                                .foregroundColor(.green)
                        }
                    }
                    .padding(12)
                    .background(Color(nsColor: .controlBackgroundColor))
                    .cornerRadius(10)

                    // Manual fields
                    VStack(alignment: .leading, spacing: 10) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(s.deviceNameLabel)
                                .font(.caption.weight(.semibold))
                                .foregroundColor(.secondary)
                            TextField("Ubuntu Workstation", text: $deviceName)
                                .textFieldStyle(.roundedBorder)
                        }

                        VStack(alignment: .leading, spacing: 4) {
                            Text(s.deviceAddressLabel)
                                .font(.caption.weight(.semibold))
                                .foregroundColor(.secondary)
                            TextField("127.0.0.1:4433", text: $deviceAddress)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(.body, design: .monospaced))
                        }

                        VStack(alignment: .leading, spacing: 4) {
                            Text(s.deviceFingerprintLabel)
                                .font(.caption.weight(.semibold))
                                .foregroundColor(.secondary)
                            TextField("SHA-256 hex", text: $deviceFingerprint)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(.body, design: .monospaced))
                        }

                        Divider().padding(.vertical, 4)

                        Text(s.permissions)
                            .font(.subheadline.weight(.semibold))
                        HStack(spacing: 16) {
                            Toggle(s.permissionView, isOn: $permissions.view)
                            Toggle(s.permissionControl, isOn: $permissions.control)
                            Toggle(s.permissionClipboard, isOn: $permissions.clipboard)
                        }

                        Toggle(s.markFavoriteToggle, isOn: $favorite)
                            .padding(.top, 4)
                    }
                    .padding(12)
                    .background(Color(nsColor: .controlBackgroundColor))
                    .cornerRadius(10)
                }
                .padding(16)
            }

            Divider()

            HStack {
                Spacer()
                Button(s.cancel) { dismiss() }
                Button {
                    saveDevice()
                } label: {
                    if isSaving {
                        ProgressView().controlSize(.small)
                    } else {
                        Text(s.addDeviceSubmit)
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(
                    isSaving
                        || deviceName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        || deviceAddress.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        || deviceFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                )
            }
            .padding(14)
        }
        .frame(width: 540, height: 480)
    }

    private func applyQrUri(silentErrors: Bool) {
        do {
            let parsed = try QrPairingUri.parse(qrUriInput)
            deviceName = parsed.hostName ?? parsed.hostDeviceId
            deviceAddress = parsed.address
            deviceFingerprint = parsed.fingerprint
            qrParseNotice = s.qrParsedSuccess
            localError = nil
        } catch {
            qrParseNotice = nil
            if !silentErrors {
                localError = error.localizedDescription
            }
        }
    }

    private func saveDevice() {
        isSaving = true
        localError = nil
        Task {
            defer { isSaving = false }
            do {
                try await store.addDevice(
                    name: deviceName.trimmingCharacters(in: .whitespacesAndNewlines),
                    address: deviceAddress.trimmingCharacters(in: .whitespacesAndNewlines),
                    fingerprint: deviceFingerprint.trimmingCharacters(in: .whitespacesAndNewlines),
                    permissions: permissions,
                    favorite: favorite
                )
                dismiss()
            } catch {
                localError = error.localizedDescription
            }
        }
    }
}
