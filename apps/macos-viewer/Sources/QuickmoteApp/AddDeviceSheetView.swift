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
    @State private var pairingTask: Task<Void, Never>?
    @State private var isSaving: Bool = false
    @State private var localError: String?

    init(store: QuickmoteStore, prefillDevice: DeviceEntry? = nil) {
        self.store = store
        self.prefillDevice = prefillDevice
        _mode = State(initialValue: .pairWithCode)
        _favorite = State(initialValue: prefillDevice?.favorite ?? false)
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
            }
            .padding(16)

            if prefillDevice == nil && !store.guest {
                DesktopChoice(labels: [s.pairWithCodeTab, s.manualAddTab], selection: mode == .pairWithCode ? 0 : 1) {
                    mode = $0 == 0 ? .pairWithCode : .manual
                }
                .frame(height: 34)
                .disabled(isSaving)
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
                        Text(store.setup.pairHelp)
                            .font(.callout)
                            .foregroundColor(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }

                    if mode == .manual {
                        TextField(store.setup.pasteLink, text: $qrUriInput)
                            .textFieldStyle(.roundedBorder)
                            .onChange(of: qrUriInput) { _ in applyQrUri(silentErrors: false) }
                    }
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
                Button(s.cancel) { pairingTask?.cancel(); dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .buttonStyle(DesktopButton(.secondary))

                if mode == .pairWithCode {
                    Button {
                        pairWithCode()
                    } label: {
                        if isSaving {
                            ProgressView().controlSize(.small)
                        } else {
                            Label(store.setup.pairNow, systemImage: "link")
                        }
                    }
                    .buttonStyle(DesktopButton(.primary))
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
                    .buttonStyle(DesktopButton(.primary))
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
        .onDisappear { pairingTask?.cancel() }
        .frame(width: 540, height: 600)
        .background(Desktop.canvas)
    }

    private var pairWithCodeFields: some View {
        VStack(alignment: .leading, spacing: 10) {
            Menu {
                ForEach(store.pairingChoices) { peer in
                    Button(peer.name) {
                        deviceName = peer.name
                        deviceAddress = CliCommandBuilder.normalizeRemoteAddress(peer.address ?? "")
                        deviceFingerprint = ""
                        pairingCode = ""
                        qrParseNotice = nil
                        localError = nil
                    }
                }
            } label: {
                Label(deviceName.isEmpty ? store.setup.choose : deviceName, systemImage: "desktopcomputer")
            }
            TextField(store.setup.paste, text: $pairingCode)
                .textFieldStyle(.roundedBorder)
                .font(.system(.title3, design: .monospaced))
                .onChange(of: pairingCode) { value in
                    if value.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("quickmote://") {
                        qrUriInput = value
                        applyQrUri(silentErrors: false)
                    }
                }
            if let notice = qrParseNotice { Text(notice).foregroundStyle(.green) }
            Text(store.setup.confirm).font(.callout)
            DisclosureGroup(store.setup.details) {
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
            }
            Toggle(s.markFavoriteToggle, isOn: $favorite)
                .disabled(store.guest)
                .padding(.top, 4)
        }
        .padding(12)
        .desktopPanel()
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
                .disabled(store.guest)
                .padding(.top, 4)
        }
        .padding(12)
        .desktopPanel()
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
        guard !pairingCode.contains("://"), pairingCode.utf8.count <= 16,
              !pairingCode.contains(where: { $0.isNewline }) else {
            localError = store.setup.failed
            return
        }
        isSaving = true
        localError = nil
        let cleanAddress = deviceAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanCode = pairingCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanName = deviceName.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanFingerprint = deviceFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)

        pairingTask = Task {
            defer { isSaving = false }
            guard !Task.isCancelled else { return }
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
                localError = store.errorMessage ?? store.setup.failed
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
