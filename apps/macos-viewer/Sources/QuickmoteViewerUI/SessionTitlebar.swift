import AppKit
import QuickmoteViewerCore
import SwiftUI

/// The accessory lives beside the native window title. AppKit reveals it with the
/// title bar in full screen, so the video never needs a hover target of its own.
struct SessionTitlebar: View {
    @ObservedObject var state: ViewerState

    @MainActor
    static func accessory(for state: ViewerState) -> NSTitlebarAccessoryViewController {
        let accessory = NSTitlebarAccessoryViewController()
        accessory.layoutAttribute = .trailing
        let host = NSHostingView(rootView: SessionTitlebar(state: state))
        host.setFrameSize(host.fittingSize)
        accessory.view = host
        return accessory
    }

    var body: some View {
        let strings = state.strings
        let status = connectionStatus
        HStack(spacing: 4) {
            HStack(spacing: 5) {
                Circle().fill(status.color).frame(width: 7, height: 7)
                Text(status.label)
                    .font(.system(size: 11, weight: .medium))
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            .help(status.label)
            .padding(.trailing, 6)

            if state.inputEnabled {
                control(
                    state.inputCaptureActive ? strings.releaseKeyboard : strings.captureKeyboard,
                    symbol: state.inputCaptureActive ? "keyboard.fill" : "keyboard",
                    shortcut: "⌃⌥⎋",
                    action: state.toggleInputCapture
                )
            }
            control(
                state.hudVisible ? strings.hideDiagnostics : strings.showDiagnostics,
                symbol: state.hudVisible ? "chart.bar.fill" : "chart.bar",
                shortcut: "⌃⌥D",
                action: state.toggleHud
            )
            Menu {
                Button(action: state.toggleLanguage) {
                    Label(state.language == .en ? "Polski" : "English", systemImage: "globe")
                }
                Button(action: state.requestToggleFullscreen) {
                    Label(strings.toggleFullscreen, systemImage: "arrow.up.left.and.arrow.down.right")
                }
                if state.inputEnabled && state.inputCaptureActive && state.gestureInterception != .disabled
                    && !state.gestureInterception.isBlockingMacOsGestures {
                    Section(strings.trackpadGesturesLabel) {
                        if let permission = state.gestureInterception.missingPermission {
                            let accessibility = permission == .accessibility
                            Button(accessibility ? strings.grantAccessibilityButton : strings.inputMonitoringButton) {
                                let pane = accessibility ? "Privacy_Accessibility" : "Privacy_ListenEvent"
                                if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
                                    NSWorkspace.shared.open(url)
                                }
                            }
                        }
                        Button(strings.retryGestureCapture) {
                            state.onRetryGestureCapture?()
                        }
                    }
                }
                Divider()
                Button(role: .destructive, action: state.requestClose) {
                    Label(strings.endSession, systemImage: "xmark.circle")
                }
            } label: {
                Image(systemName: "ellipsis.circle")
                    .frame(width: 26, height: 22)
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .accessibilityLabel(strings.sessionControls)
            .help(strings.sessionControls)
        }
        .frame(width: 212, height: 22, alignment: .trailing)
        .padding(.trailing, 8)
    }

    private func control(
        _ title: String, symbol: String, shortcut: String, action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .frame(width: 26, height: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .accessibilityLabel(title)
        .help("\(title)  \(shortcut)")
    }

    private var connectionStatus: (color: Color, label: String) {
        switch state.streamPhase {
        case .waiting:
            return (.orange, state.strings.waitingForVideoStream)
        case .streaming:
            return (.green, state.strings.streaming)
        case .ended:
            return (.gray, state.strings.streamEnded)
        case .error(let detail):
            return (.red, "\(state.strings.streamError): \(detail)")
        }
    }
}
