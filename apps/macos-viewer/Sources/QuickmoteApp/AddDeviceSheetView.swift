import QuickmoteAppCore
import SwiftUI

private enum AddDeviceMode: String, CaseIterable, Identifiable {
    case pairWithCode
    case manual

    var id: String { rawValue }
}

/// Modal sheet for 1-step QUIC pairing with a remote device using an 8-character code
/// (or pasted `quickmote://pair?...` QR URI), or manually adding a paired device.
struct AddDeviceSheetView: View {
    @ObservedObject var store: QuickmoteStore
    let prefillDevice: DeviceEntry?
    @Environment(\.dismiss) private var dismiss

    @State private var mode: AddDeviceMode
    @State private var qrUriInput: String = ""
    @State private var qrParseNotice: String?
    @State private var pairingCode: String = ""
    @State private var deviceName: String
    @State private var deviceAddress: String
    @State private var deviceFingerprint: String = ""
    @State private var permissions: PermissionSet = .mvpDefault
    @State private var favorite: Bool = false
    @State private var isSaving: Bool = false
    @State private var localError: String?

    init(store: QuickmoteStore, prefillDevice: DeviceEntry? = nil) {
        self.store = store
        self.prefillDevice = prefillDevice
        _mode = State(initialValue: .pairWithCode)
        _deviceName = State(initialValue: prefillDevice?.name ?? "")
        let initialAddr = prefillDevice?.address.map { CliCommandBuilder.normalizeRemoteAddress($0) } ?? ""
        _deviceAddress = State(initialValue: initialAddr)
    }

    private var s: AppStrings { store.strings }

    private var headerTitle: String {
        if let prefillDevice {
            return "\(s.pairWithDeviceTitle): \(prefillDevice.name)"
        }
        return s.addDeviceSheetTitle
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Label(
                    headerTitle,
                    systemImage: mode == .pairWithCode ? "qrcode" : "plus.circle"
                )
                .font(.title3.weight(.semibold))
                Spacer()
                Button(s.cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(16)

            if prefillDevice == nil {
                Picker("", selection: $mode) {
                    Text(s.pairWithCodeTab).tag(AddDeviceMode.pairWithCode)
                    Text(s.manualAddTab).tag(AddDeviceMode.manual)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 16)
                .padding(.bottom, 12)
            }

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let error = localError {
                        HStack(alignment: .top, spacing: 8) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundColor(.red)
                                .padding(.top, 2)
                            Text(error)
                                .font(.callout)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.red.opacity(0.1))
                        .cornerRadius(8)
                    }

                    if mode == .pairWithCode {
                        Text(s.pairWithCodeInstructions)
                            .font(.callout)
                            .foregroundColor(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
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

                    if mode == .pairWithCode {
                        pairWithCodeFields
                    } else {
                        manualFields
                    }
                }
                .padding(16)
            }

            Divider()

            HStack {
                Spacer()
                Button(s.cancel) { dismiss() }

                if mode == .pairWithCode {
                    Button {
                        pairWithCode()
                    } label: {
                        if isSaving {
                            ProgressView().controlSize(.small)
                        } else {
                            Label(s.pairButton, systemImage: "link")
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(
                        isSaving
                            || pairingCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                            || deviceAddress.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    )
                } else {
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
            }
            .padding(14)
        }
        .frame(width: 540, height: mode == .pairWithCode ? 500 : 520)
    }

    private var pairWithCodeFields: some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 4) {
                Text(s.pairingCodeFieldLabel)
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.secondary)
                TextField(s.pairingCodePlaceholder, text: $pairingCode)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(.title3, design: .monospaced))
                    .onChange(of: pairingCode) { newValue in
                        if newValue.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("quickmote://pair?") {
                            qrUriInput = newValue
                            applyQrUri(silentErrors: true)
                        }
                    }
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
                Text("\(s.deviceNameLabel) (\(s.optionalLabel))")
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.secondary)
                TextField("Ubuntu Workstation", text: $deviceName)
                    .textFieldStyle(.roundedBorder)
            }

            VStack(alignment: .leading, spacing: 4) {
                Text("\(s.deviceFingerprintLabel) (\(s.optionalLabel))")
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.secondary)
                TextField("SHA-256 hex", text: $deviceFingerprint)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(.body, design: .monospaced))
            }

            Toggle(s.markFavoriteToggle, isOn: $favorite)
                .padding(.top, 4)
        }
        .padding(12)
        .background(Color(nsColor: .controlBackgroundColor))
        .cornerRadius(10)
    }

    private var manualFields: some View {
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

    private func applyQrUri(silentErrors: Bool) {
        do {
            let parsed = try QrPairingUri.parse(qrUriInput)
            deviceName = parsed.hostName ?? parsed.hostDeviceId
            deviceAddress = CliCommandBuilder.normalizeRemoteAddress(parsed.address)
            deviceFingerprint = parsed.fingerprint
            pairingCode = parsed.code
            qrParseNotice = s.qrParsedSuccess
            localError = nil
        } catch {
            qrParseNotice = nil
            if !silentErrors {
                localError = error.localizedDescription
            }
        }
    }

    private func pairWithCode() {
        isSaving = true
        localError = nil
        let cleanAddress = deviceAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanCode = pairingCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanName = deviceName.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanFingerprint = deviceFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)

        Task {
            defer { isSaving = false }
            let ok = await store.pairRemote(
                remoteAddress: cleanAddress,
                code: cleanCode,
                peerName: cleanName.isEmpty ? nil : cleanName,
                expectedFingerprint: cleanFingerprint.isEmpty ? nil : cleanFingerprint,
                favorite: favorite
            )
            if ok {
                dismiss()
            } else {
                localError = store.errorMessage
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
