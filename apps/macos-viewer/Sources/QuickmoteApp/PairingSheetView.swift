import AppKit
import CoreImage
import QuickmoteAppCore
import SwiftUI

/// Modal sheet for generating a 5-minute single-use pairing code + CoreImage QR code
/// and authorizing a connecting client (`quickmote-m2 pair --accept-code`).
struct PairingSheetView: View {
    @ObservedObject var store: QuickmoteStore
    @Environment(\.dismiss) private var dismiss

    @State private var challenge: PairGenerateResponse?
    @State private var isGenerating: Bool = false
    @State private var nowUnixSecs: UInt64 = UInt64(Date().timeIntervalSince1970)
    @State private var copiedKind: String?
    @State private var localError: String?

    // Accept connecting client form
    @State private var acceptCode: String = ""
    @State private var peerName: String = ""
    @State private var peerFingerprint: String = ""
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

                    // Section 1: Generated single-use code & QR
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(spacing: 16) {
                            qrImageBox

                            VStack(alignment: .leading, spacing: 8) {
                                Text(s.pairingCodeLabel)
                                    .font(.caption.weight(.semibold))
                                    .foregroundColor(.secondary)

                                if let challenge {
                                    Text(challenge.code)
                                        .font(.system(size: 28, weight: .bold, design: .monospaced))
                                        .textSelection(.enabled)

                                    countdownView(expiresAt: challenge.expiresAtSecs)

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
                                                copiedKind == "qr" ? s.copiedFeedback : s.copyQrUri,
                                                systemImage: copiedKind == "qr" ? "checkmark" : "link"
                                            )
                                        }
                                        .buttonStyle(.bordered)

                                        Button {
                                            generateCode()
                                        } label: {
                                            Label(s.regenerateCodeButton, systemImage: "arrow.clockwise")
                                        }
                                        .buttonStyle(.bordered)
                                        .disabled(isGenerating)
                                    }
                                    .padding(.top, 4)
                                } else {
                                    ProgressView()
                                        .controlSize(.small)
                                }
                            }
                        }
                    }
                    .padding(14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(nsColor: .controlBackgroundColor))
                    .cornerRadius(10)

                    // Section 2: Authorize Connecting Client (--accept-code)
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

                        HStack(spacing: 16) {
                            Toggle(s.permissionView, isOn: $permissions.view)
                            Toggle(s.permissionControl, isOn: $permissions.control)
                            Toggle(s.permissionClipboard, isOn: $permissions.clipboard)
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
                                isAccepting
                                    || acceptCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                    || peerName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                    || peerFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                            )
                        }
                    }
                    .padding(14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(nsColor: .controlBackgroundColor))
                    .cornerRadius(10)
                }
                .padding(16)
            }
        }
        .frame(width: 640, height: 540)
        .onAppear {
            // Ensure the QUIC host listener is active on port 4433 so the remote device can
            // complete 1-step code pairing immediately after entering the displayed code.
            if !store.hostState.isRunning {
                store.setHostEnabled(true)
            }
            if challenge == nil {
                generateCode()
            }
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

            if let qrUri = challenge?.qrUri, let nsImage = QrCodeRenderer.render(text: qrUri, size: 156) {
                Image(nsImage: nsImage)
                    .interpolation(.none)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 154, height: 154)
            } else {
                ProgressView()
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
