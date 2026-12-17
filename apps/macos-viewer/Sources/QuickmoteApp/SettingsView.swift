import QuickmoteAppCore
import SwiftUI

/// Native macOS preferences pane for language, host streaming, viewer client, and binary paths.
struct SettingsView: View {
    @ObservedObject var store: QuickmoteStore
    private var s: AppStrings { store.strings }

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

            Section(s.binariesSectionTitle) {
                binaryRow(label: s.cliBinaryLabel, path: store.cliBinaryPath)
                binaryRow(label: s.viewerBinaryLabel, path: store.viewerBinaryPath)
            }
        }
        .formStyle(.grouped)
        .padding(.vertical, 6)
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
