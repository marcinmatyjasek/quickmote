import AppKit
import CoreImage
import QuickmoteAppCore
import SwiftUI

/// Modal sheet for generating a 5-minute single-use pairing code + CoreImage QR code
/// and authorizing a connecting client (`quickmote-cli pair --accept-code`).
struct PairingSheetView: View {
    @ObservedObject var store: QuickmoteStore
    @Environment(\.dismiss) private var dismiss

    @State private var testInput = ""
    @State private var approved = false
    @State private var challenge: PairGenerateResponse?
    @State private var isGenerating: Bool = false
    @State private var nowUnixSecs: UInt64 = UInt64(Date().timeIntervalSince1970)
    @State private var copiedKind: String?
    @State private var localError: String?

    // Accept connecting client form
    @State private var acceptCode: String = ""
    @State private var peerName: String = ""
    @State private var peerFingerprint: String = ""
    @State private var selectedPreset: PermissionPresetChoice = .myDevices
    @State private var permissions: PermissionSet = .mvpDefault
    @State private var isAccepting: Bool = false
    @State private var acceptedResult: PairAcceptResponse?

    private let timer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()
    private var s: AppStrings { store.strings }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Label(s.pairingSheetTitle, systemImage: "qrcode")
                    .font(.title3.weight(.semibold))
                Spacer()
                Button(s.close) { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(16)

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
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

                    if !store.permissions.screenRecordingGranted {
                        Button(s.openPrivacySettings) { store.openScreenRecordingSettings() }
                    }
                    if !store.permissions.accessibilityGranted {
                        Button(s.openAccessibilitySettings) { store.requestAccessibilityPermission() }
                    }
                    if let error = store.errorMessage { Text(error).foregroundStyle(.red) }
                    if let peer = store.pairedPeer {
                        Text(store.setup.pairDone + " " + peer)
                        Text(store.setup.check)
                        TextField(store.setup.testInput, text: $testInput).textFieldStyle(.roundedBorder)
                        Text(store.setup.backgroundHelp).font(.callout)
                    } else if store.canInvite {
                        // Section 1: Generated single-use code & QR
                        VStack(alignment: .leading, spacing: 12) {
                            HStack(spacing: 16) {
                                qrImageBox

                                VStack(alignment: .leading, spacing: 8) {
                                    Text(s.pairingCodeLabel)
                                        .font(.caption.weight(.semibold))
                                        .foregroundColor(.secondary)

                                    if let challenge, challenge.expiresAtSecs > nowUnixSecs {
                                        Text(challenge.code)
                                            .font(.system(size: 28, weight: .bold, design: .monospaced))
                                            .textSelection(.enabled)

                                        countdownView(expiresAt: challenge.expiresAtSecs)
                                        if approved {
                                            Label(store.setup.ready, systemImage: "checkmark.circle")
                                        } else {
                                            Text(store.setup.confirm).font(.callout)
                                            Button(store.setup.approve) {
                                                isGenerating = true
                                                Task {
                                                    defer { isGenerating = false }
                                                    do {
                                                        try await store.approveInvitation(challenge.code)
                                                        approved = true
                                                        localError = nil
                                                    } catch { localError = store.setup.renew }
                                                }
                                            }.buttonStyle(.borderedProminent).disabled(isGenerating)
                                        }

                                        Text("\(s.hostAddressUsedLabel): \(store.hostState.listeningAddress ?? store.advertisedHostAddress)")
                                            .font(.caption)
                                            .foregroundColor(.secondary)

                                        HStack(spacing: 8) {
                                            Button {
                                                store.copyToPasteboard(challenge.code)
                                                flashCopied("code")
                                            } label: {
                                                Label(
                                                    copiedKind == "code" ? s.copiedFeedback : s.copyCode,
                                                    systemImage: copiedKind == "code" ? "checkmark" : "doc.on.doc"
                                                )
                                            }
                                            .buttonStyle(.bordered)

                                            Button {
                                                store.copyToPasteboard(challenge.qrUri)
                                                flashCopied("qr")
                                            } label: {
                                                Label(
                                                    copiedKind == "qr" ? s.copiedFeedback : store.setup.copyLink,
                                                    systemImage: copiedKind == "qr" ? "checkmark" : "link"
                                                )
                                            }
                                            .buttonStyle(.bordered)
                                        }
                                        .padding(.top, 4)
                                        Button {
                                            generateCode()
                                        } label: {
                                            Label(s.regenerateCodeButton, systemImage: "arrow.clockwise")
                                        }
                                        .buttonStyle(.bordered)
                                        .disabled(isGenerating)
                                    } else {
                                        if challenge != nil {
                                            Button(s.expiredLabel) { generateCode() }.disabled(isGenerating)
                                        } else if isGenerating { ProgressView() }
                                        else { Button(s.regenerateCodeButton) { generateCode() } }
                                    }
                                }
                            }
                        }
                        .padding(14)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .desktopPanel()

                        DisclosureGroup(store.setup.details) {
                            VStack(alignment: .leading, spacing: 10) {
                                Text(s.acceptClientSectionTitle)
                                    .font(.headline)

                                if let accepted = acceptedResult {
                                    VStack(alignment: .leading, spacing: 4) {
                                        Label(s.pairingAcceptedBanner, systemImage: "checkmark.seal.fill")
                                            .font(.callout.weight(.semibold))
                                            .foregroundColor(.green)
                                        Text("\(accepted.peerName) · \(s.confirmationCodeLabel): \(accepted.confirmationCode)")
                                            .font(.system(.caption, design: .monospaced))
                                    }
                                    .padding(10)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(Color.green.opacity(0.12))
                                    .cornerRadius(8)
                                }

                                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                                    GridRow {
                                        Text(s.acceptClientCodeField)
                                            .font(.callout)
                                            .foregroundColor(.secondary)
                                        TextField("ABCD-EFGH", text: $acceptCode)
                                            .textFieldStyle(.roundedBorder)
                                            .font(.system(.body, design: .monospaced))
                                    }
                                    GridRow {
                                        Text(s.acceptClientNameField)
                                            .font(.callout)
                                            .foregroundColor(.secondary)
                                        TextField("Ubuntu Desktop", text: $peerName)
                                            .textFieldStyle(.roundedBorder)
                                    }
                                    GridRow {
                                        Text(s.acceptClientFingerprintField)
                                            .font(.callout)
                                            .foregroundColor(.secondary)
                                        TextField("SHA-256 hex", text: $peerFingerprint)
                                            .textFieldStyle(.roundedBorder)
                                            .font(.system(.body, design: .monospaced))
                                    }
                                }

                                VStack(alignment: .leading, spacing: 6) {
                                    HStack {
                                        Text(s.permissionPresetLabel)
                                            .font(.callout.weight(.medium))
                                        Spacer()
                                        Picker(s.permissionPresetLabel, selection: $selectedPreset) {
                                            ForEach(PermissionPresetChoice.allCases) { preset in
                                                Text(preset.title(for: store.settings.language)).tag(preset)
                                            }
                                        }
                                        .labelsHidden()
                                        .frame(width: 200)
                                        .onChange(of: selectedPreset) { preset in
                                            if preset != .custom {
                                                permissions = preset.defaultPermissionSet
                                            }
                                        }
                                    }
                                    Text(selectedPreset.description(for: store.settings.language))
                                        .font(.caption)
                                        .foregroundColor(.secondary)
                                }

                                HStack(spacing: 16) {
                                    Toggle(s.permissionView, isOn: Binding(
                                        get: { permissions.view },
                                        set: { permissions.view = $0; selectedPreset = .custom }
                                    ))
                                    Toggle(s.permissionControl, isOn: Binding(
                                        get: { permissions.control },
                                        set: { permissions.control = $0; selectedPreset = .custom }
                                    ))
                                    Toggle(s.permissionClipboard, isOn: Binding(
                                        get: { permissions.clipboard },
                                        set: { permissions.clipboard = $0; selectedPreset = .custom }
                                    ))
                                }
                                .padding(.top, 4)

                                HStack {
                                    Spacer()
                                    Button {
                                        acceptClient()
                                    } label: {
                                        if isAccepting {
                                            ProgressView().controlSize(.small)
                                        } else {
                                            Label(s.acceptClientButton, systemImage: "checkmark.shield")
                                        }
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .disabled(
                                        !approved || isAccepting
                                            || acceptCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                            || peerName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                            || peerFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                    )
                                }
                            }
                            .padding(14)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .desktopPanel()
                        }
                    } else {
                        Text(store.hostState.isRunning ? s.hostStarting : store.setup.networkStart)
                        Button(store.setup.retry) { store.setHostEnabled(true) }
                    }
                }
                .padding(16)
            }
        }
        .frame(width: 640, height: 540)
        .background(Desktop.canvas)
        .onAppear { if store.canInvite { generateCode() } }
        .onChange(of: store.canInvite) { ready in
            if ready && challenge == nil && !isGenerating { generateCode() }
        }
        .onReceive(timer) { date in
            nowUnixSecs = UInt64(date.timeIntervalSince1970)
        }
    }

    @ViewBuilder
    private var qrImageBox: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 10)
                .fill(Color.white)
                .frame(width: 170, height: 170)
                .shadow(color: .black.opacity(0.08), radius: 3)

            if let challenge, challenge.expiresAtSecs > nowUnixSecs,
               let nsImage = QrCodeRenderer.render(text: challenge.qrUri, size: 156) {
                Image(nsImage: nsImage)
                    .interpolation(.none)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 154, height: 154)
            } else {
                Image(systemName: "qrcode")
            }
        }
    }

    @ViewBuilder
    private func countdownView(expiresAt: UInt64) -> some View {
        if expiresAt > nowUnixSecs {
            let remaining = expiresAt - nowUnixSecs
            let mins = remaining / 60
            let secs = remaining % 60
            HStack(spacing: 6) {
                Image(systemName: "clock")
                    .foregroundColor(remaining < 30 ? .orange : .secondary)
                Text("\(s.expiresInPrefix) \(String(format: "%d:%02d", mins, secs))")
                    .font(.callout.monospacedDigit())
                    .foregroundColor(remaining < 30 ? .orange : .secondary)
            }
        } else {
            Label(s.expiredLabel, systemImage: "clock.badge.exclamationmark")
                .font(.callout)
                .foregroundColor(.red)
        }
    }

    private func generateCode() {
        isGenerating = true
        approved = false
        challenge = nil
        localError = nil
        Task {
            defer { isGenerating = false }
            do {
                let response = try await store.generatePairingCode()
                challenge = response
                acceptCode = response.code
                nowUnixSecs = UInt64(Date().timeIntervalSince1970)
            } catch {
                localError = error.localizedDescription
            }
        }
    }

    private func acceptClient() {
        isAccepting = true
        localError = nil
        Task {
            defer { isAccepting = false }
            do {
                let result = try await store.acceptPairing(
                    code: acceptCode.trimmingCharacters(in: .whitespacesAndNewlines),
                    peerName: peerName.trimmingCharacters(in: .whitespacesAndNewlines),
                    peerFingerprint: peerFingerprint.trimmingCharacters(in: .whitespacesAndNewlines),
                    permissions: permissions
                )
                challenge = nil
                acceptCode = ""
                approved = false
                acceptedResult = result
            } catch {
                localError = error.localizedDescription
            }
        }
    }

    private func flashCopied(_ kind: String) {
        copiedKind = kind
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
            if copiedKind == kind {
                copiedKind = nil
            }
        }
    }
}

/// CoreImage QR code generator producing razor-sharp nearest-neighbor upscaled `NSImage` bitmaps.
private enum QrCodeRenderer {
    private static let context = CIContext(options: nil)

    static func render(text: String, size: CGFloat) -> NSImage? {
        guard let data = text.data(using: .utf8),
              let filter = CIFilter(name: "CIQRCodeGenerator")
        else {
            return nil
        }
        filter.setValue(data, forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")

        guard let outputImage = filter.outputImage, outputImage.extent.width > 0 else {
            return nil
        }
        let scale = max(1.0, floor(size / outputImage.extent.width))
        let transformed = outputImage.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        guard let cgImage = context.createCGImage(transformed, from: transformed.extent) else {
            return nil
        }
        return NSImage(
            cgImage: cgImage,
            size: NSSize(width: transformed.extent.width, height: transformed.extent.height)
        )
    }
}
